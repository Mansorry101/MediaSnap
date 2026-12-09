#include "R3DSDK.h"
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

using namespace R3DSDK;

extern "C" {

struct MsR3dFrame {
    uint32_t width;
    uint32_t height;
    uint8_t* rgb_data;
    size_t rgb_len;
};

struct MsR3dClipResult {
    int status; // 0 = OK
    uint32_t orig_width;
    uint32_t orig_height;
    uint64_t frame_count;
    double fps;
    double duration_sec;
    char camera[128];
    char sensor[128];
    char redcode[128];
    char lens[128];
    uint32_t iso;
    uint32_t kelvin;
    int has_rmd;
    MsR3dFrame* frames;
    size_t decoded_frames;
};

static void copy_str(char* dst, size_t cap, const std::string& src) {
    if (!dst || cap == 0) return;
    size_t n = std::min(cap - 1, src.size());
    std::memcpy(dst, src.data(), n);
    dst[n] = '\0';
}

static uint8_t* alloc_aligned_16(size_t size, void** raw_out) {
    void* raw = std::malloc(size + 16);
    if (!raw) {
        *raw_out = nullptr;
        return nullptr;
    }
    *raw_out = raw;
    uintptr_t addr = reinterpret_cast<uintptr_t>(raw);
    uintptr_t aligned = (addr + 15U) & ~static_cast<uintptr_t>(15U);
    return reinterpret_cast<uint8_t*>(aligned);
}

int ms_r3d_init(const char* lib_dir_utf8) {
    if (!lib_dir_utf8 || !lib_dir_utf8[0]) {
        return static_cast<int>(ISInvalidPath);
    }
    InitializeStatus st = InitializeSdk(lib_dir_utf8, OPTION_RED_NONE);
    return static_cast<int>(st);
}

void ms_r3d_finalize() {
    FinalizeSdk();
}

const char* ms_r3d_version() {
    const char* v = GetSdkVersion();
    return v ? v : "";
}

static bool is_log_or_linear(ImageGammaCurve g) {
    return g == ImageGammaLinear || g == ImageGammaLog3G10 || g == ImageGammaLog3G12 ||
           g == ImageGammaREDlogFilm || g == ImageGammaREDlog ||
           g == ImageGammaPDlog685 || g == ImageGammaPDlog985 || g == ImageGammaCustomPDlog;
}

static void pick_mode_for_tier(size_t orig_w, int tier, VideoDecodeMode& mode, size_t& div) {
    // tier: 0 = fast (1/16), 1 = balanced (1/8), 2 = high (1/4)
    if (tier <= 0) {
        div = 16;
    } else if (tier == 1) {
        div = 8;
    } else {
        div = 4;
    }
    // Keep decoded thumbnail width at least ~160px on smaller clips
    while (div > 2 && (orig_w / div) < 160) {
        div /= 2;
    }
    // Ensure output width is divisible by 4 so 8-bit BGRA row stride (w*4) is 16-byte aligned
    while (div > 2 && ((orig_w / div) % 4) != 0) {
        div /= 2;
    }

    switch (div) {
        case 16: mode = DECODE_SIXTEENTH_RES_GOOD; break;
        case 8:  mode = DECODE_EIGHT_RES_GOOD; break;
        case 4:  mode = DECODE_QUARTER_RES_GOOD; break;
        default: mode = DECODE_HALF_RES_GOOD; div = 2; break;
    }
}

int ms_r3d_decode_clip(
    const char* path_utf8,
    int quality_tier,
    int max_frames,
    MsR3dClipResult* out
) {
    if (!out) return -1;
    std::memset(out, 0, sizeof(MsR3dClipResult));
    if (!path_utf8 || !path_utf8[0]) {
        out->status = -2;
        return -2;
    }

    Clip clip(path_utf8);
    if (clip.Status() != LSClipLoaded) {
        out->status = static_cast<int>(clip.Status()) + 100;
        return out->status;
    }

    size_t orig_w = clip.Width();
    size_t orig_h = clip.Height();
    size_t frame_count = clip.VideoFrameCount();
    float fps = clip.VideoAudioFramerate();

    out->orig_width = static_cast<uint32_t>(orig_w);
    out->orig_height = static_cast<uint32_t>(orig_h);
    out->frame_count = static_cast<uint64_t>(frame_count);
    out->fps = static_cast<double>(fps);
    if (fps > 0.0f && frame_count > 0) {
        out->duration_sec = static_cast<double>(frame_count) / static_cast<double>(fps);
    }
    out->has_rmd = clip.RmdSidecarPresent() ? 1 : 0;

    if (clip.MetadataExists(RMD_CAMERA_MODEL)) {
        copy_str(out->camera, sizeof(out->camera), clip.MetadataItemAsString(RMD_CAMERA_MODEL));
    }
    if (clip.MetadataExists(RMD_SENSOR_NAME)) {
        copy_str(out->sensor, sizeof(out->sensor), clip.MetadataItemAsString(RMD_SENSOR_NAME));
    }
    if (clip.MetadataExists(RMD_REDCODE)) {
        copy_str(out->redcode, sizeof(out->redcode), clip.MetadataItemAsString(RMD_REDCODE));
    }
    if (clip.MetadataExists(RMD_LENS_NAME)) {
        copy_str(out->lens, sizeof(out->lens), clip.MetadataItemAsString(RMD_LENS_NAME));
    }

    ImageProcessingSettings ip;
    clip.GetDefaultImageProcessingSettings(ip);
    out->iso = static_cast<uint32_t>(ip.ISO);
    out->kelvin = static_cast<uint32_t>(std::round(ip.Kelvin));

    // Ensure viewable Rec.709 / IPP2 preview color instead of flat Log3G10 / REDWideGamutRGB / Linear
    if (ip.Version == ColorVersion3) {
        if (ip.ImagePipelineMode == Primary_Development_Only ||
            is_log_or_linear(ip.GammaCurve) ||
            ip.ColorSpace == ImageColorREDWideGamutRGB ||
            (!clip.RmdSidecarPresent() && ip.OutputToneMap == ToneMap_None)) {
            ip.ImagePipelineMode = Full_Graded;
            ip.ColorSpace = ImageColorRec709;
            ip.GammaCurve = ImageGammaBT1886;
            ip.OutputToneMap = ToneMap_Medium;
            ip.HighlightRollOff = RollOff_Soft;
        }
    } else if (ip.Version == ColorVersion2) {
        if (is_log_or_linear(ip.GammaCurve) || ip.ColorSpace == ImageColorREDWideGamutRGB) {
            ip.ColorSpace = ImageColorRec709;
            ip.GammaCurve = ImageGammaREDgamma4;
        }
    }
    ip.CheckBounds();

    if (orig_w == 0 || orig_h == 0 || frame_count == 0 || max_frames <= 0) {
        out->status = 0;
        return 0;
    }

    VideoDecodeMode mode;
    size_t div = 8;
    pick_mode_for_tier(orig_w, quality_tier, mode, div);
    size_t dec_w = orig_w / div;
    size_t dec_h = orig_h / div;
    if (dec_w == 0 || dec_h == 0) {
        out->status = 0;
        return 0;
    }

    // Evenly distributed midpoint frame indices (matches FFmpeg & sequence sampling)
    size_t want = static_cast<size_t>(std::max(1, std::min(max_frames, 8)));
    if (want > frame_count) want = frame_count;

    std::vector<size_t> indices;
    indices.reserve(want);
    if (want == 1) {
        indices.push_back(frame_count / 2);
    } else {
        for (size_t i = 0; i < want; ++i) {
            double frac = (static_cast<double>(i) + 0.5) / static_cast<double>(want);
            size_t idx = static_cast<size_t>(std::floor(frac * static_cast<double>(frame_count)));
            if (idx >= frame_count) idx = frame_count - 1;
            if (indices.empty() || indices.back() != idx) {
                indices.push_back(idx);
            }
        }
    }

    bool use_16bit = ((dec_w * 4) % 16 != 0);
    size_t buf_bytes = use_16bit ? (dec_w * dec_h * 3 * 2) : (dec_w * dec_h * 4);
    void* raw_buf = nullptr;
    uint8_t* aligned_buf = alloc_aligned_16(buf_bytes, &raw_buf);
    if (!aligned_buf) {
        out->status = -3;
        return -3;
    }

    VideoDecodeJob job;
    job.Mode = mode;
    job.PixelType = use_16bit ? PixelType_16Bit_RGB_Interleaved : PixelType_8Bit_BGRA_Interleaved;
    job.OutputBuffer = aligned_buf;
    job.OutputBufferSize = buf_bytes;
    job.ImageProcessing = &ip;

    std::vector<MsR3dFrame> results;
    results.reserve(indices.size());

    for (size_t idx : indices) {
        DecodeStatus ds = clip.DecodeVideoFrame(idx, job);
        if (ds == DSIsDroppedFrame && idx + 1 < frame_count) {
            ds = clip.DecodeVideoFrame(idx + 1, job);
        } else if (ds == DSIsDroppedFrame && idx > 0) {
            ds = clip.DecodeVideoFrame(idx - 1, job);
        }

        // If 8-bit BGRA rejected due to row stride alignment, fallback once to 16-bit RGB interleaved
        if (ds == DSOutputBufferInvalid && !use_16bit) {
            std::free(raw_buf);
            use_16bit = true;
            buf_bytes = dec_w * dec_h * 3 * 2;
            aligned_buf = alloc_aligned_16(buf_bytes, &raw_buf);
            if (!aligned_buf) break;
            job.PixelType = PixelType_16Bit_RGB_Interleaved;
            job.OutputBuffer = aligned_buf;
            job.OutputBufferSize = buf_bytes;
            ds = clip.DecodeVideoFrame(idx, job);
        }

        if (ds != DSDecodeOK) {
            continue;
        }

        size_t rgb_len = dec_w * dec_h * 3;
        uint8_t* rgb = static_cast<uint8_t*>(std::malloc(rgb_len));
        if (!rgb) continue;

        if (!use_16bit) {
            // Convert BGRA8 -> RGB8
            const uint8_t* src = aligned_buf;
            size_t pixels = dec_w * dec_h;
            for (size_t p = 0; p < pixels; ++p) {
                rgb[p * 3 + 0] = src[p * 4 + 2];
                rgb[p * 3 + 1] = src[p * 4 + 1];
                rgb[p * 3 + 2] = src[p * 4 + 0];
            }
        } else {
            // Convert 16-bit RGB interleaved -> RGB8
            const uint16_t* src16 = reinterpret_cast<const uint16_t*>(aligned_buf);
            for (size_t i = 0; i < rgb_len; ++i) {
                rgb[i] = static_cast<uint8_t>(src16[i] >> 8);
            }
        }

        MsR3dFrame fr;
        fr.width = static_cast<uint32_t>(dec_w);
        fr.height = static_cast<uint32_t>(dec_h);
        fr.rgb_data = rgb;
        fr.rgb_len = rgb_len;
        results.push_back(fr);
    }

    std::free(raw_buf);

    if (!results.empty()) {
        out->frames = static_cast<MsR3dFrame*>(std::malloc(results.size() * sizeof(MsR3dFrame)));
        if (out->frames) {
            std::memcpy(out->frames, results.data(), results.size() * sizeof(MsR3dFrame));
            out->decoded_frames = results.size();
        } else {
            for (auto& fr : results) std::free(fr.rgb_data);
        }
    }

    out->status = 0;
    return 0;
}

void ms_r3d_free_result(MsR3dClipResult* res) {
    if (!res) return;
    if (res->frames) {
        for (size_t i = 0; i < res->decoded_frames; ++i) {
            std::free(res->frames[i].rgb_data);
        }
        std::free(res->frames);
        res->frames = nullptr;
        res->decoded_frames = 0;
    }
}

} // extern "C"
