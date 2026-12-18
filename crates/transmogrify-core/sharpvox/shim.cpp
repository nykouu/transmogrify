// Transmogrify's C interface to SharpVox: one speaker per handle, a voice
// preset with its rate and pitch, and speech handed back as it is made.
#include <cstdint>
#include <string>

#include "platform/lib/SharpVox.h"
#include "include/VoicePresets.h"

namespace {
struct Speaker {
    SharpVox::SharpVoxSpeaker speaker;
    void (*sink)(const int16_t*, int32_t, void*) = nullptr;
    void* userdata = nullptr;
};

void forward(SharpVox::SharpVoxSpeaker*, const int16_t* samples, int32_t count, void* userdata) {
    auto* s = static_cast<Speaker*>(userdata);
    if (s->sink) s->sink(samples, count, s->userdata);
}
}  // namespace

extern "C" {

void* tm_sharpvox_new(void) {
    try {
        return new Speaker;
    } catch (...) {
        return nullptr;
    }
}

void tm_sharpvox_free(void* handle) { delete static_cast<Speaker*>(handle); }

int32_t tm_sharpvox_sample_rate(void* handle) {
    return static_cast<Speaker*>(handle)->speaker.SampleRate;
}

// Uses a preset by name, with its speaking rate and pitch scaled. Returns
// false if there is no such preset.
int tm_sharpvox_voice(void* handle, const char* name, float rate_scale, float pitch_scale) {
    SharpVox::VoiceData voice;
    if (!SharpVox::VoicePresets::TryGet(name, voice)) return 0;
    auto* s = static_cast<Speaker*>(handle);
    voice.Rate = static_cast<int16_t>(voice.Rate * rate_scale + 0.5f);
    voice.PitchHz = static_cast<int16_t>(voice.PitchHz * pitch_scale + 0.5f);
    s->speaker.Rate = voice.Rate;
    s->speaker.PitchHz = voice.PitchHz;
    s->speaker.ApplyVoiceData(voice);
    return 1;
}

int tm_sharpvox_speak(void* handle, const char* text,
                      void (*sink)(const int16_t*, int32_t, void*), void* userdata) {
    auto* s = static_cast<Speaker*>(handle);
    s->sink = sink;
    s->userdata = userdata;
    try {
        s->speaker.Speak(std::string(text), forward, s);
    } catch (...) {
        s->sink = nullptr;
        return 0;
    }
    s->sink = nullptr;
    return 1;
}
}
