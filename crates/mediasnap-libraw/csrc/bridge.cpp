#include "libraw/libraw.h"
#include <cstdint>
#include <cstdlib>
#include <cstring>

extern "C" {

enum MsLibRawImageKind : int32_t {
    MS_IMG_NONE = 0,
    MS_IMG_JPEG = 1,
    MS_IMG_RGB8 = 2,
};

struct MsLibRawResult {
    int32_t status;         // 0 = OK, otherwise LibRaw error code
    int32_t kind;           // MsLibRawImageKind
    uint32_t img_width;     // width of decoded RGB8 (0 for JPEG)
    uint32_t img_height;    // height of decoded RGB8 (0 for JPEG)
    uint8_t* data;          // heap-allocated buffer
    size_t data_len;

    // Metadata
    uint32_t raw_width;
    uint32_t raw_height;
    int32_t flip;           // EXIF/LibRaw flip code
    float iso_speed;
    float shutter;
    float aperture;
    float focal_len;
    int64_t timestamp;
    char make[64];
    char model[64];
    char lens[128];
};

static void copy_str(char* dst, size_t cap, const char* src) {
    if (!dst || cap == 0) return;
    if (!src) {
        dst[0] = '\0';
        return;
    }
    std::strncpy(dst, src, cap - 1);
    dst[cap - 1] = '\0';
}

static void populate_meta(LibRaw& lr, MsLibRawResult& out) {
    out.raw_width = lr.imgdata.sizes.iwidth > 0 ? lr.imgdata.sizes.iwidth : lr.imgdata.sizes.width;
    out.raw_height = lr.imgdata.sizes.iheight > 0 ? lr.imgdata.sizes.iheight : lr.imgdata.sizes.height;
    out.flip = lr.imgdata.sizes.flip;
    out.iso_speed = lr.imgdata.other.iso_speed;
    out.shutter = lr.imgdata.other.shutter;
    out.aperture = lr.imgdata.other.aperture;
    out.focal_len = lr.imgdata.other.focal_len;
    out.timestamp = static_cast<int64_t>(lr.imgdata.other.timestamp);
    copy_str(out.make, sizeof(out.make), lr.imgdata.idata.make);
    copy_str(out.model, sizeof(out.model), lr.imgdata.idata.model);
    if (lr.imgdata.lens.Lens[0] != '\0') {
        copy_str(out.lens, sizeof(out.lens), lr.imgdata.lens.Lens);
    } else if (lr.imgdata.lens.makernotes.Lens[0] != '\0') {
        copy_str(out.lens, sizeof(out.lens), lr.imgdata.lens.makernotes.Lens);
    }
}

static int run_extract(LibRaw& lr, int prefer_thumb, int allow_demosaic, MsLibRawResult* out) {
    populate_meta(lr, *out);

    // 1. Try fast embedded thumbnail / preview first (JPEG or RGB bitmap)
    if (prefer_thumb) {
        if (lr.unpack_thumb() == LIBRAW_SUCCESS) {
            int err = 0;
            libraw_processed_image_t* thumb = lr.dcraw_make_mem_thumb(&err);
            if (thumb && err == LIBRAW_SUCCESS && thumb->data_size > 0) {
                if (thumb->type == LIBRAW_IMAGE_JPEG) {
                    out->data = static_cast<uint8_t*>(std::malloc(thumb->data_size));
                    if (out->data) {
                        std::memcpy(out->data, thumb->data, thumb->data_size);
                        out->data_len = thumb->data_size;
                        out->kind = MS_IMG_JPEG;
                        out->status = 0;
                        LibRaw::dcraw_clear_mem(thumb);
                        return 0;
                    }
                } else if (thumb->type == LIBRAW_IMAGE_BITMAP && thumb->colors == 3 && thumb->bits == 8) {
                    out->data = static_cast<uint8_t*>(std::malloc(thumb->data_size));
                    if (out->data) {
                        std::memcpy(out->data, thumb->data, thumb->data_size);
                        out->data_len = thumb->data_size;
                        out->img_width = thumb->width;
                        out->img_height = thumb->height;
                        out->kind = MS_IMG_RGB8;
                        out->status = 0;
                        LibRaw::dcraw_clear_mem(thumb);
                        return 0;
                    }
                }
            }
            if (thumb) {
                LibRaw::dcraw_clear_mem(thumb);
            }
        }
    }

    if (!allow_demosaic) {
        out->status = 0;
        out->kind = MS_IMG_NONE;
        return 0;
    }

    // 2. Fallback: ultra-fast half-size LibRaw demosaic (crucial for bare CinemaDNG / DNG without embedded JPEG)
    lr.imgdata.params.half_size = 1;
    lr.imgdata.params.use_camera_wb = 1;
    lr.imgdata.params.use_auto_wb = 0;
    lr.imgdata.params.no_auto_bright = 0;
    lr.imgdata.params.output_bps = 8;
    lr.imgdata.params.user_qual = 0; // fastest linear interpolation for thumbnail generation
    lr.imgdata.params.output_color = 1; // sRGB

    int rc = lr.unpack();
    if (rc != LIBRAW_SUCCESS) {
        out->status = rc;
        return rc;
    }
    rc = lr.dcraw_process();
    if (rc != LIBRAW_SUCCESS) {
        out->status = rc;
        return rc;
    }

    int err = 0;
    libraw_processed_image_t* img = lr.dcraw_make_mem_image(&err);
    if (!img || err != LIBRAW_SUCCESS) {
        if (img) LibRaw::dcraw_clear_mem(img);
        out->status = err != 0 ? err : -1;
        return out->status;
    }

    if (img->type == LIBRAW_IMAGE_BITMAP && img->colors == 3 && img->bits == 8 && img->data_size > 0) {
        out->data = static_cast<uint8_t*>(std::malloc(img->data_size));
        if (out->data) {
            std::memcpy(out->data, img->data, img->data_size);
            out->data_len = img->data_size;
            out->img_width = img->width;
            out->img_height = img->height;
            out->kind = MS_IMG_RGB8;
            out->status = 0;
        } else {
            out->status = -2;
        }
    } else {
        out->status = -3;
    }

    LibRaw::dcraw_clear_mem(img);
    return out->status;
}

#ifdef _WIN32
int ms_libraw_extract_w(const uint16_t* wpath, int prefer_thumb, int allow_demosaic, MsLibRawResult* out) {
    if (!wpath || !out) return -1;
    std::memset(out, 0, sizeof(MsLibRawResult));

    LibRaw lr;
    int rc = lr.open_file(reinterpret_cast<const wchar_t*>(wpath));
    if (rc != LIBRAW_SUCCESS) {
        out->status = rc;
        return rc;
    }
    return run_extract(lr, prefer_thumb, allow_demosaic, out);
}
#endif

int ms_libraw_extract_utf8(const char* path, int prefer_thumb, int allow_demosaic, MsLibRawResult* out) {
    if (!path || !out) return -1;
    std::memset(out, 0, sizeof(MsLibRawResult));

    LibRaw lr;
    int rc = lr.open_file(path);
    if (rc != LIBRAW_SUCCESS) {
        out->status = rc;
        return rc;
    }
    return run_extract(lr, prefer_thumb, allow_demosaic, out);
}

void ms_libraw_free(MsLibRawResult* out) {
    if (out && out->data) {
        std::free(out->data);
        out->data = nullptr;
        out->data_len = 0;
    }
}

const char* ms_libraw_version() {
    return LibRaw::version();
}

} // extern "C"
