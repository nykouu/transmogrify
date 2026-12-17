//! The networks of RVC, without weights, and how to add them.
//!
//! `scripts/make-rvc-graphs.py` writes the graphs. Weights have the same
//! names there as in RVC's own files.

use std::collections::{BTreeSet, HashMap};

use anyhow::{anyhow, Result};

use super::torch::{Checkpoint, Value};

pub const RMVPE: &[u8] = include_bytes!("../../rvc/rmvpe.onnx");

pub fn hubert(version: u32) -> &'static [u8] {
    if version == 1 {
        include_bytes!("../../rvc/hubert-v1.onnx")
    } else {
        include_bytes!("../../rvc/hubert-v2.onnx")
    }
}

/// A kind of voice: RVC version, sample rate and how it makes its sound.
pub struct Shape {
    pub version: u32,
    pub rate: u32,
    /// Steps from 100 frames a second to the sample rate.
    steps: &'static [i64],
    pitched: &'static [u8],
    flat: &'static [u8],
}

macro_rules! shape {
    ($version:literal, $rate:literal, $steps:expr, $name:literal) => {
        Shape {
            version: $version,
            rate: $rate,
            steps: &$steps,
            pitched: include_bytes!(concat!("../../rvc/voice-", $name, ".onnx")),
            flat: include_bytes!(concat!("../../rvc/voice-", $name, "-flat.onnx")),
        }
    };
}

static SHAPES: [Shape; 6] = [
    shape!(1, 32_000, [10, 4, 2, 2, 2], "v1-32k"),
    shape!(1, 40_000, [10, 10, 2, 2], "v1-40k"),
    shape!(1, 48_000, [10, 6, 2, 2, 2], "v1-48k"),
    shape!(2, 32_000, [10, 8, 2, 2], "v2-32k"),
    shape!(2, 40_000, [10, 10, 2, 2], "v2-40k"),
    shape!(2, 48_000, [12, 10, 2, 2], "v2-48k"),
];

impl Shape {
    pub fn find(version: u32, rate: u32, steps: &[i64]) -> Option<&'static Self> {
        SHAPES
            .iter()
            .find(|shape| (shape.version, shape.rate, shape.steps) == (version, rate, steps))
    }

    /// Samples in 10 ms.
    pub fn hop(&self) -> usize {
        self.rate as usize / 100
    }

    /// Numbers that describe what is said in a frame.
    pub fn features(&self) -> usize {
        if self.version == 1 {
            256
        } else {
            768
        }
    }

    pub fn graph(&self, pitched: bool) -> &'static [u8] {
        if pitched {
            self.pitched
        } else {
            self.flat
        }
    }
}

/// The dotted names a graph uses: all of them are weights.
fn names_in(graph: &[u8]) -> BTreeSet<&str> {
    let mut found = BTreeSet::new();
    for at in 0..graph.len().saturating_sub(1) {
        // An input of a step: field 1, then its length.
        if graph[at] != 10 {
            continue;
        }
        let Some(name) = graph.get(at + 2..at + 2 + usize::from(graph[at + 1])) else {
            continue;
        };
        let Some(dot) = name.iter().rposition(|byte| *byte == b'.') else {
            continue;
        };
        let known = matches!(
            &name[dot + 1..],
            b"weight"
                | b"bias"
                | b"gamma"
                | b"beta"
                | b"running_mean"
                | b"running_var"
                | b"emb_rel_k"
                | b"emb_rel_v"
                | b"weight_g"
                | b"weight_v"
                | b"weight_ih_l0"
                | b"weight_hh_l0"
                | b"bias_ih_l0"
                | b"bias_hh_l0"
                | b"weight_ih_l0_reverse"
                | b"weight_hh_l0_reverse"
                | b"bias_ih_l0_reverse"
                | b"bias_hh_l0_reverse"
        );
        let plain = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_');
        if known && name[0].is_ascii_lowercase() && name.iter().all(plain) {
            found.extend(std::str::from_utf8(name));
        }
    }
    found
}

fn varint(out: &mut Vec<u8>, mut number: usize) {
    while number > 127 {
        out.push(number as u8 | 128);
        number >>= 7;
    }
    out.push(number as u8);
}

/// Field `number` with `length` bytes to follow.
fn field(out: &mut Vec<u8>, number: usize, length: usize) {
    varint(out, number << 3 | 2);
    varint(out, length);
}

/// Adds the weights in `dict` to a graph. ONNX files are protocol buffers,
/// where appending means adding: what follows the graph is one more graph
/// that has nothing but weights.
pub fn fill(graph: &[u8], model: &mut Checkpoint, dict: &Value) -> Result<Vec<u8>> {
    let tensors: HashMap<String, usize> = model
        .tensors(dict)
        .into_iter()
        .map(|(name, tensor)| {
            // Newer versions of PyTorch have other names for these two.
            let name = name
                .replace("parametrizations.weight.original0", "weight_g")
                .replace("parametrizations.weight.original1", "weight_v");
            (name, tensor)
        })
        .collect();
    let mut weights = Vec::new();
    for name in names_in(graph) {
        let tensor = *tensors
            .get(name)
            .ok_or_else(|| anyhow!("the model has no {name}"))?;
        let (shape, numbers) = model.read(tensor)?;
        let mut head = Vec::new();
        for size in shape {
            varint(&mut head, 1 << 3);
            varint(&mut head, size);
        }
        // The kind of number: 32-bit floating point.
        head.extend([2 << 3, 1]);
        field(&mut head, 8, name.len());
        head.extend(name.as_bytes());
        field(&mut head, 9, numbers.len() * 4);
        field(&mut weights, 5, head.len() + numbers.len() * 4);
        weights.extend(head);
        weights.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
    }
    let mut all = Vec::with_capacity(graph.len() + weights.len() + 16);
    all.extend(graph);
    field(&mut all, 7, weights.len());
    all.append(&mut weights);
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphs_name_their_weights() {
        let names = names_in(RMVPE);
        assert_eq!(names.len(), 623);
        assert!(names.contains("fc.0.gru.weight_hh_l0_reverse"));
        for shape in &SHAPES {
            let pitched = names_in(shape.graph(true));
            let flat = names_in(shape.graph(false));
            assert!(pitched.contains("dec.m_source.l_linear.weight"));
            assert!(flat.len() < pitched.len() && flat.is_subset(&pitched));
            assert_eq!(shape.steps.iter().product::<i64>(), shape.hop() as i64);
        }
    }
}
