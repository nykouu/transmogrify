#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Writes the networks RVC voices need, without their weights.

    scripts/make-rvc-graphs.py crates/transmogrify-core/rvc

Only needed after changing this file; the results are in the repository. Every
weight keeps the name it has in RVC's own files, so a voice is loaded by adding
its weights to the graph that has its shape. Needs torch and onnx.

Networks, with the sizes that are set when one is loaded:

hubert-v1, hubert-v2   audio [1, samples] at 16 kHz -> feats [1, read, 256 or 768]
rmvpe                  mel [1, 128, read] -> hidden [1, read, 360]
voice-*                feats [1, read, 256 or 768], pitch [1, read], rnd [1, 192, shaped],
                       source [1, 1, samples], marks [1, made] -> audio [1, 1, samples]

A voice reads `read` frames of 10 ms, but only makes sound for the last `made`
of them, which is what keeps it fast enough to use live. `marks` is not used
for anything but its length.
"""

import math
import sys
import warnings
from pathlib import Path

import onnx
import torch
import torch.nn.functional as F
from torch import nn

ONNX_VERSION = 17


class Weights(nn.Module):
    """Holds weights under the dotted names that they have in RVC's files."""

    def put(self, name, *shape):
        *path, last = name.split(".")
        at = self
        for part in path:
            if part not in at._modules:
                at.add_module(part, Weights())
            at = at._modules[part]
        at.register_parameter(last, nn.Parameter(torch.randn(*shape) * 0.02))

    def get(self, name):
        *path, last = name.split(".")
        at = self
        for part in path:
            at = at._modules[part]
        return at._parameters[last]

    def normed(self, name, dim=0):
        """A weight that is stored as a direction and a length."""
        v, g = self.get(name + ".weight_v"), self.get(name + ".weight_g")
        others = [d for d in range(3) if d != dim]
        return v * (g / torch.sqrt((v * v).sum(others, keepdim=True)))

    def convolve(self, name, x, **options):
        return F.conv1d(x, self.get(name + ".weight"), self.get(name + ".bias"), **options)

    def linear(self, name, x):
        return x @ self.get(name + ".weight").t() + self.get(name + ".bias")

    def put_conv(self, name, out, into, size, bias=True, normed=False, flipped=False):
        shape = (into, out, size) if flipped else (out, into, size)
        if normed:
            self.put(name + ".weight_g", shape[0], 1, 1)
            self.put(name + ".weight_v", *shape)
        else:
            self.put(name + ".weight", *shape)
        if bias:
            self.put(name + ".bias", out)

    def put_linear(self, name, out, into):
        self.put(name + ".weight", out, into)
        self.put(name + ".bias", out)


def layer_norm(x, size, weight, bias):
    return F.layer_norm(x, (size,), weight, bias, 1e-5)


class Voice(Weights):
    """RVC's synthesizer: text encoder, flow (backwards) and HiFi-GAN."""

    LAYERS, HEADS, WIDTH, REACH = 6, 2, 192, 10

    def __init__(self, features, rates, sizes, pitched):
        super().__init__()
        self.rates, self.sizes, self.pitched = rates, sizes, pitched
        wide, half = self.WIDTH, self.WIDTH // 2
        self.put_linear("enc_p.emb_phone", wide, features)
        if pitched:
            self.put("enc_p.emb_pitch.weight", 256, wide)
        for n in range(self.LAYERS):
            at = f"enc_p.encoder.attn_layers.{n}."
            for part in "qkvo":
                self.put_conv(f"{at}conv_{part}", wide, wide, 1)
            for part in "kv":
                self.put(f"{at}emb_rel_{part}", 1, 2 * self.REACH + 1, wide // self.HEADS)
            for part in "12":
                self.put(f"enc_p.encoder.norm_layers_{part}.{n}.gamma", wide)
                self.put(f"enc_p.encoder.norm_layers_{part}.{n}.beta", wide)
            self.put_conv(f"enc_p.encoder.ffn_layers.{n}.conv_1", 768, wide, 3)
            self.put_conv(f"enc_p.encoder.ffn_layers.{n}.conv_2", wide, 768, 3)
        self.put_conv("enc_p.proj", 2 * wide, wide, 1)
        for n in (0, 2, 4, 6):
            at = f"flow.flows.{n}."
            self.put_conv(at + "pre", wide, half, 1)
            self.put_conv(at + "post", half, wide, 1)
            self.put_conv(at + "enc.cond_layer", 2 * wide * 3, 256, 1, normed=True)
            for k in range(3):
                self.put_conv(f"{at}enc.in_layers.{k}", 2 * wide, wide, 5, normed=True)
                out = 2 * wide if k < 2 else wide
                self.put_conv(f"{at}enc.res_skip_layers.{k}", out, wide, 1, normed=True)
        self.put("emb_g.weight", 109, 256)
        self.put_conv("dec.conv_pre", 512, wide, 7)
        self.put_conv("dec.cond", 512, 256, 1)
        for n, size in enumerate(sizes):
            into, out = 512 >> n, 256 >> n
            self.put_conv(f"dec.ups.{n}", out, into, size, normed=True, flipped=True)
            if pitched:
                left = math.prod(rates[n + 1 :])
                kernel = 2 * left if n + 1 < len(rates) else 1
                self.put_conv(f"dec.noise_convs.{n}", out, 1, kernel)
            for j, width in enumerate((3, 7, 11)):
                for part in "12":
                    for k in range(3):
                        name = f"dec.resblocks.{3 * n + j}.convs{part}.{k}"
                        self.put_conv(name, out, out, width, normed=True)
        self.put_conv("dec.conv_post", 1, 512 >> len(rates), 7, bias=False)
        if pitched:
            self.put_linear("dec.m_source.l_linear", 1, 1)

    def attention(self, at, x):
        size = self.WIDTH // self.HEADS
        split = lambda y: y.reshape(1, self.HEADS, size, -1).transpose(2, 3)
        q, k, v = (split(self.convolve(f"{at}conv_{part}", x)) for part in "qkv")
        q = q / math.sqrt(size)
        # How far apart two frames are; only near ones have a weight for it.
        # Counted with a running sum, which every graphics card can do.
        count = torch.cumsum(torch.ones_like(x[0, 0]), 0)
        apart = count[None, :] - count[:, None]
        near = (apart.abs() <= self.REACH).to(x.dtype)
        index = (apart.clamp(-self.REACH, self.REACH) + self.REACH).long()
        index = index[None, None].expand(1, self.HEADS, -1, -1)
        by_distance = q @ self.get(at + "emb_rel_k").transpose(1, 2)[None]
        scores = q @ k.transpose(2, 3) + by_distance.gather(3, index) * near
        weights = scores.softmax(-1)
        out = weights @ v
        zeros = torch.zeros_like(by_distance)
        totals = zeros.scatter_add(3, index, weights * near)
        out = out + totals @ self.get(at + "emb_rel_v")[None]
        return self.convolve(at + "conv_o", out.transpose(2, 3).reshape(1, self.WIDTH, -1))

    def encode(self, feats, pitch):
        x = self.linear("enc_p.emb_phone", feats)
        if self.pitched:
            x = x + F.embedding(pitch, self.get("enc_p.emb_pitch.weight"))
        x = F.leaky_relu(x * math.sqrt(self.WIDTH), 0.1).transpose(1, 2)
        for n in range(self.LAYERS):
            norm = lambda part, y: layer_norm(
                y.transpose(1, 2),
                self.WIDTH,
                self.get(f"enc_p.encoder.norm_layers_{part}.{n}.gamma"),
                self.get(f"enc_p.encoder.norm_layers_{part}.{n}.beta"),
            ).transpose(1, 2)
            x = norm(1, x + self.attention(f"enc_p.encoder.attn_layers.{n}.", x))
            y = torch.relu(self.convolve(f"enc_p.encoder.ffn_layers.{n}.conv_1", x, padding=1))
            x = norm(2, x + self.convolve(f"enc_p.encoder.ffn_layers.{n}.conv_2", y, padding=1))
        return x

    def unflow(self, x, speaker):
        wide = self.WIDTH
        for n in (6, 4, 2, 0):
            at = f"flow.flows.{n}."
            near, far = x[:, 96:].flip(1), x[:, :96].flip(1)
            y = self.convolve(at + "pre", near)
            cond = F.conv1d(speaker, self.normed(at + "enc.cond_layer"),
                            self.get(at + "enc.cond_layer.bias"))
            total = 0
            for k in range(3):
                name = f"{at}enc.in_layers.{k}"
                a = F.conv1d(y, self.normed(name), self.get(name + ".bias"), padding=2)
                a = a + cond[:, 2 * wide * k : 2 * wide * (k + 1)]
                a = torch.tanh(a[:, :wide]) * torch.sigmoid(a[:, wide:])
                name = f"{at}enc.res_skip_layers.{k}"
                a = F.conv1d(a, self.normed(name), self.get(name + ".bias"))
                if k < 2:
                    y, total = y + a[:, :wide], total + a[:, wide:]
                else:
                    total = total + a
            x = torch.cat([near, far - self.convolve(at + "post", total)], 1)
        return x

    def sing(self, x, speaker, source):
        x = self.convolve("dec.conv_pre", x, padding=3) + self.convolve("dec.cond", speaker)
        if self.pitched:
            source = torch.tanh(
                source * self.get("dec.m_source.l_linear.weight")[None]
                + self.get("dec.m_source.l_linear.bias")
            )
        for n, (rate, size) in enumerate(zip(self.rates, self.sizes)):
            name = f"dec.ups.{n}"
            x = F.conv_transpose1d(F.leaky_relu(x, 0.1), self.normed(name),
                                   self.get(name + ".bias"), stride=rate,
                                   padding=(size - rate) // 2)
            if self.pitched:
                left = math.prod(self.rates[n + 1 :])
                x = x + self.convolve(f"dec.noise_convs.{n}", source, stride=left, padding=left // 2)
            total = 0
            for j, width in enumerate((3, 7, 11)):
                y = x
                for k, step in enumerate((1, 3, 5)):
                    a = f"dec.resblocks.{3 * n + j}.convs1.{k}"
                    b = f"dec.resblocks.{3 * n + j}.convs2.{k}"
                    z = F.conv1d(F.leaky_relu(y, 0.1), self.normed(a), self.get(a + ".bias"),
                                 dilation=step, padding=step * (width - 1) // 2)
                    z = F.conv1d(F.leaky_relu(z, 0.1), self.normed(b), self.get(b + ".bias"),
                                 padding=(width - 1) // 2)
                    y = y + z
                total = total + y
            x = total / 3
        x = F.leaky_relu(x, 0.01)
        return torch.tanh(F.conv1d(x, self.get("dec.conv_post.weight"), padding=3))

    def forward(self, feats, pitch, rnd, source, marks):
        speaker = self.get("emb_g.weight")[:1, :, None]
        x = self.encode(feats, pitch)
        x = x[:, :, x.shape[2] - rnd.shape[2] :]
        mean, spread = self.convolve("enc_p.proj", x).split(self.WIDTH, 1)
        x = self.unflow(mean + torch.exp(spread) * rnd * 0.66666, speaker)
        x = x[:, :, x.shape[2] - marks.shape[1] :]
        return self.sing(x, speaker, source)


class Hubert(Weights):
    """Content features: what is said, with little of who says it."""

    STEPS = ((10, 5), (3, 2), (3, 2), (3, 2), (3, 2), (2, 2), (2, 2))

    def __init__(self, version):
        super().__init__()
        self.version, self.layers = version, 9 if version == 1 else 12
        for n, (size, _) in enumerate(self.STEPS):
            self.put_conv(f"feature_extractor.conv_layers.{n}.conv",
                          512, 1 if n == 0 else 512, size, bias=False)
        self.norm("feature_extractor.conv_layers.0.layer_norm", 512)
        self.norm("feature_projection.layer_norm", 512)
        self.put_linear("feature_projection.projection", 768, 512)
        position = "encoder.pos_conv_embed.conv"
        self.put(position + ".weight_g", 1, 1, 128)
        self.put(position + ".weight_v", 768, 48, 128)
        self.put(position + ".bias", 768)
        self.norm("encoder.layer_norm", 768)
        for n in range(self.layers):
            at = f"encoder.layers.{n}."
            for part in ("q_proj", "k_proj", "v_proj", "out_proj"):
                self.put_linear(f"{at}attention.{part}", 768, 768)
            self.norm(at + "layer_norm", 768)
            self.norm(at + "final_layer_norm", 768)
            self.put_linear(at + "feed_forward.intermediate_dense", 3072, 768)
            self.put_linear(at + "feed_forward.output_dense", 768, 3072)
        if version == 1:
            self.put_linear("final_proj", 256, 768)

    def norm(self, name, size):
        self.put(name + ".weight", size)
        self.put(name + ".bias", size)

    def normalize(self, name, x, size=768):
        return layer_norm(x, size, self.get(name + ".weight"), self.get(name + ".bias"))

    def forward(self, audio):
        x = audio[:, None]
        for n, (_, stride) in enumerate(self.STEPS):
            name = f"feature_extractor.conv_layers.{n}."
            x = F.conv1d(x, self.get(name + "conv.weight"), stride=stride)
            if n == 0:
                # Every channel has its own level, taken over the whole piece.
                x = x - x.mean(2, keepdim=True)
                x = x / torch.sqrt((x * x).mean(2, keepdim=True) + 1e-5)
                x = (x * self.get(name + "layer_norm.weight")[None, :, None]
                     + self.get(name + "layer_norm.bias")[None, :, None])
            x = F.gelu(x)
        x = self.normalize("feature_projection.layer_norm", x.transpose(1, 2), 512)
        x = self.linear("feature_projection.projection", x)
        name = "encoder.pos_conv_embed.conv"
        y = F.conv1d(x.transpose(1, 2), self.normed(name, dim=2), self.get(name + ".bias"),
                     padding=64, groups=16)
        x = self.normalize("encoder.layer_norm", x + F.gelu(y[:, :, :-1]).transpose(1, 2))
        for n in range(self.layers):
            at = f"encoder.layers.{n}."
            q, k, v = (
                self.linear(f"{at}attention.{part}_proj", x).reshape(1, -1, 12, 64).transpose(1, 2)
                for part in "qkv"
            )
            y = (q @ k.transpose(2, 3) / 8.0).softmax(-1) @ v
            y = self.linear(at + "attention.out_proj", y.transpose(1, 2).reshape(1, -1, 768))
            x = self.normalize(at + "layer_norm", x + y)
            y = F.gelu(self.linear(at + "feed_forward.intermediate_dense", x))
            y = self.linear(at + "feed_forward.output_dense", y)
            x = self.normalize(at + "final_layer_norm", x + y)
        return self.linear("final_proj", x) if self.version == 1 else x


class Rmvpe(Weights):
    """How high the voice is, 100 times a second."""

    def __init__(self):
        super().__init__()
        self.batch("unet.encoder.bn", 1)
        sizes = [1, 16, 32, 64, 128, 256]
        for n in range(5):
            self.blocks(f"unet.encoder.layers.{n}.conv", sizes[n], sizes[n + 1])
        for n in range(4):
            self.blocks(f"unet.intermediate.layers.{n}.conv", 256 if n == 0 else 512, 512)
        for n in range(5):
            into, out = 512 >> n, 256 >> n
            self.put(f"unet.decoder.layers.{n}.conv1.0.weight", into, out, 3, 3)
            self.batch(f"unet.decoder.layers.{n}.conv1.1", out)
            self.blocks(f"unet.decoder.layers.{n}.conv2", 2 * out, out)
        self.put("cnn.weight", 3, 16, 3, 3)
        self.put("cnn.bias", 3)
        for end in ("", "_reverse"):
            self.put("fc.0.gru.weight_ih_l0" + end, 768, 384)
            self.put("fc.0.gru.weight_hh_l0" + end, 768, 256)
            self.put("fc.0.gru.bias_ih_l0" + end, 768)
            self.put("fc.0.gru.bias_hh_l0" + end, 768)
        self.put_linear("fc.1", 360, 512)

    def batch(self, name, size):
        for part in ("weight", "bias", "running_mean", "running_var"):
            self.put(f"{name}.{part}", size)

    def blocks(self, name, into, out):
        for n in range(4):
            first = into if n == 0 else out
            self.put(f"{name}.{n}.conv.0.weight", out, first, 3, 3)
            self.batch(f"{name}.{n}.conv.1", out)
            self.put(f"{name}.{n}.conv.3.weight", out, out, 3, 3)
            self.batch(f"{name}.{n}.conv.4", out)
            if first != out:
                self.put(f"{name}.{n}.shortcut.weight", out, first, 1, 1)
                self.put(f"{name}.{n}.shortcut.bias", out)

    def level(self, name, x):
        part = lambda p: self.get(f"{name}.{p}")
        return F.batch_norm(x, part("running_mean"), part("running_var"), part("weight"),
                            part("bias"), False)

    def run_blocks(self, name, x):
        for n in range(4):
            at, kept = f"{name}.{n}.", x
            for conv, batch in ((0, 1), (3, 4)):
                x = F.conv2d(x, self.get(f"{at}conv.{conv}.weight"), padding=1)
                x = torch.relu(self.level(f"{at}conv.{batch}", x))
            if kept.shape[1] != x.shape[1]:
                kept = F.conv2d(kept, self.get(at + "shortcut.weight"), self.get(at + "shortcut.bias"))
            x = x + kept
        return x

    def forward(self, mel):
        x = self.level("unet.encoder.bn", mel.transpose(1, 2)[:, None])
        kept = []
        for n in range(5):
            x = self.run_blocks(f"unet.encoder.layers.{n}.conv", x)
            kept.append(x)
            x = F.avg_pool2d(x, 2)
        for n in range(4):
            x = self.run_blocks(f"unet.intermediate.layers.{n}.conv", x)
        for n in range(5):
            at = f"unet.decoder.layers.{n}."
            x = F.conv_transpose2d(x, self.get(at + "conv1.0.weight"), stride=2, padding=1,
                                   output_padding=1)
            x = torch.relu(self.level(at + "conv1.1", x))
            x = self.run_blocks(at + "conv2", torch.cat([x, kept.pop()], 1))
        x = F.conv2d(x, self.get("cnn.weight"), self.get("cnn.bias"), padding=1)
        x = x.transpose(1, 2).flatten(2)
        weights = [
            self.get(f"fc.0.gru.{part}_l0{end}")
            for end in ("", "_reverse")
            for part in ("weight_ih", "weight_hh", "bias_ih", "bias_hh")
        ]
        start = torch.zeros(2, 1, 256)
        x = torch._VF.gru(x, start, weights, True, 1, 0.0, False, True, True)[0]
        return torch.sigmoid(self.linear("fc.1", x))


def write(network, name, inputs, output, sizes, folder):
    path = folder / f"{name}.onnx"
    network.eval()
    names = list(inputs)
    with torch.no_grad(), warnings.catch_warnings():
        warnings.simplefilter("ignore")
        torch.onnx.export(
            network, tuple(inputs.values()), str(path), input_names=names, output_names=[output],
            dynamic_axes=sizes, opset_version=ONNX_VERSION, do_constant_folding=False, dynamo=False,
            training=torch.onnx.TrainingMode.EVAL,
        )
    model = onnx.load(str(path))
    used = {i.name for i in model.graph.input} - set(names)
    assert not used, used
    missing = set(dict(network.named_parameters())) - {w.name for w in model.graph.initializer}
    assert not missing, sorted(missing)[:5]
    del model.graph.initializer[:]
    del model.graph.value_info[:]
    for node in model.graph.node:
        node.ClearField("doc_string")
        node.ClearField("name")
    path.write_bytes(model.SerializeToString())
    print(f"{path.name}: {path.stat().st_size >> 10} KB, {len(model.graph.node)} steps")


# Version, sample rate in kHz -> features, upsampling steps and their sizes.
SHAPES = {
    "v1-32k": (256, (10, 4, 2, 2, 2), (16, 16, 4, 4, 4)),
    "v1-40k": (256, (10, 10, 2, 2), (16, 16, 4, 4)),
    "v1-48k": (256, (10, 6, 2, 2, 2), (16, 16, 4, 4, 4)),
    "v2-32k": (768, (10, 8, 2, 2), (20, 16, 4, 4)),
    "v2-40k": (768, (10, 10, 2, 2), (16, 16, 4, 4)),
    "v2-48k": (768, (12, 10, 2, 2), (24, 20, 4, 4)),
}


def voice_inputs(features, hop, read=60, shaped=40, made=20):
    return {
        "feats": torch.randn(1, read, features),
        "pitch": torch.randint(1, 255, (1, read)),
        "rnd": torch.randn(1, 192, shaped),
        "source": torch.randn(1, 1, made * hop) * 0.1,
        "marks": torch.zeros(1, made),
    }


def main():
    folder = Path(sys.argv[1])
    folder.mkdir(parents=True, exist_ok=True)
    for version in (1, 2):
        write(Hubert(version), f"hubert-v{version}", {"audio": torch.randn(1, 16000)}, "feats",
              {"audio": {1: "samples"}, "feats": {1: "read"}}, folder)
    write(Rmvpe(), "rmvpe", {"mel": torch.randn(1, 128, 64)}, "hidden",
          {"mel": {2: "read"}, "hidden": {1: "read"}}, folder)
    for name, (features, rates, sizes) in SHAPES.items():
        for pitched in (True, False):
            network = Voice(features, rates, sizes, pitched)
            inputs = voice_inputs(features, math.prod(rates))
            write(network, f"voice-{name}" + ("" if pitched else "-flat"), inputs, "audio",
                  {"feats": {1: "read"}, "pitch": {1: "read"}, "rnd": {2: "shaped"},
                   "source": {2: "samples"}, "marks": {1: "made"}, "audio": {2: "samples"}},
                  folder)


if __name__ == "__main__":
    main()
