// The only ABI surface: no LibRaw structs or C++ exceptions cross into Rust.
// Parameter assignments port rawpy 0.27.1 Params and apply_params (MIT).
#include "libraw/libraw.h"
#include "lcms2.h"
#ifdef _OPENMP
#include <omp.h>
#endif
#include <algorithm>
#include <cstddef>
#include <cstring>
#include <new>

namespace {
thread_local int gr_tls_max_threads = 0;

using GrThreadsFn = int (*)(int);
using GrParForFn = void (*)(int, void (*)(int, void*), void*);
using GrParForSlotsFn = void (*)(int, int, void (*)(int, int, void*), void*);

GrThreadsFn gr_hooks_threads = nullptr;
GrParForFn gr_hooks_par_for = nullptr;
GrParForSlotsFn gr_hooks_par_for_slots = nullptr;
} // namespace

extern "C" void gr_register_parallel_hooks(
    GrThreadsFn threads_fn,
    GrParForFn par_for_fn,
    GrParForSlotsFn par_for_slots_fn)
{
    gr_hooks_threads = threads_fn;
    gr_hooks_par_for = par_for_fn;
    gr_hooks_par_for_slots = par_for_slots_fn;
}

extern "C" int gr_parallel_threads(int max_cap) {
    if (max_cap <= 1) return 1;
    if (gr_hooks_threads) {
        int n = gr_hooks_threads(max_cap);
        return n > 1 ? n : 1;
    }
    return 1;
}

extern "C" void gr_parallel_for(int count, void (*body)(int, void*), void* ctx) {
    if (count <= 0) return;
    if (count > 1 && gr_hooks_par_for) {
        gr_hooks_par_for(count, body, ctx);
        return;
    }
    for (int i = 0; i < count; i++) {
        body(i, ctx);
    }
}

extern "C" void gr_parallel_for_slots(int count, int num_slots, void (*body)(int, int, void*), void* ctx) {
    if (count <= 0) return;
    if (count > 1 && num_slots > 1 && gr_hooks_par_for_slots) {
        gr_hooks_par_for_slots(count, num_slots, body, ctx);
        return;
    }
    for (int i = 0; i < count; i++) {
        body(i, 0, ctx);
    }
}

extern "C" void gr_set_max_threads(int n) {
    gr_tls_max_threads = n;
}

extern "C" int gr_omp_threads() {
#ifdef _OPENMP
    int max_t = omp_get_max_threads();
    if (max_t < 1) max_t = 1;
    // Cap the default team size to 8 (matching xtrans_demosaic's max_tile_workers
    // and typical AHD tile-row count) so scale_colors, AHD, and convert_to_rgb
    // share one consistent OpenMP team without resizing or oversubscribing E-cores.
    int cap = gr_tls_max_threads > 0 ? gr_tls_max_threads : 8;
    return cap < max_t ? cap : max_t;
#else
    return 1;
#endif
}

struct GrainyMeta {
    unsigned sizes[8]; // raw_h, raw_w, h, w, top, left, ih, iw
    double pixel_aspect;
    int flip, colors;
    unsigned filters, black[4], white, linear_max[4];
    float camera_wb[4], daylight_wb[4], rgb_xyz[12], color_matrix[12];
    float iso, shutter, aperture, focal;
    long long timestamp;
    char color_desc[5], make[64], model[64], serial[64], lens[128];
};

class GrainyRaw : public LibRaw {
public:
    void metadata(GrainyMeta* m) {
        std::memset(m, 0, sizeof(*m));
        const auto& s = imgdata.sizes; const auto& c = imgdata.rawdata.color;
        unsigned sz[] = {s.raw_height,s.raw_width,s.height,s.width,s.top_margin,s.left_margin,s.iheight,s.iwidth};
        std::copy(sz,sz+8,m->sizes); m->pixel_aspect=s.pixel_aspect; m->flip=s.flip;
        m->colors=imgdata.idata.colors; m->filters=imgdata.idata.filters;
        std::memcpy(m->camera_wb,c.cam_mul,sizeof(m->camera_wb));
        std::memcpy(m->daylight_wb,c.pre_mul,sizeof(m->daylight_wb));
        std::memcpy(m->rgb_xyz,c.cam_xyz,sizeof(m->rgb_xyz));
        std::memcpy(m->color_matrix,c.cmatrix,sizeof(m->color_matrix));
        m->white=c.maximum; std::memcpy(m->linear_max,c.linear_max,sizeof(m->linear_max));
        // rawpy adjust_bl_: adjust a scratch copy, restoring the processing state.
        auto saved=imgdata.color; imgdata.color=c; adjust_bl();
        for(int i=0;i<4;i++)m->black[i]=imgdata.color.cblack[i];
        imgdata.color=saved;
        std::memcpy(m->color_desc,imgdata.idata.cdesc,4);
        std::strncpy(m->make,imgdata.idata.make,63); std::strncpy(m->model,imgdata.idata.model,63);
        std::strncpy(m->serial,imgdata.shootinginfo.BodySerial,63);
        std::strncpy(m->lens,imgdata.lens.Lens,127);
        m->iso=imgdata.other.iso_speed; m->shutter=imgdata.other.shutter;
        m->aperture=imgdata.other.aperture; m->focal=imgdata.other.focal_len;
        m->timestamp=static_cast<long long>(imgdata.other.timestamp);
    }

    void configure_params(int mode, int half) {
        auto& p = imgdata.params;
        p.user_qual = -1;
        p.half_size = half;
        p.four_color_rgb = 0;
        p.dcb_iterations = 0;
        p.dcb_enhance_fl = 0;
        p.fbdd_noiserd = 0;
        p.threshold = 0;
        p.med_passes = 0;
        p.use_camera_wb = (mode != 0);
        p.use_auto_wb = 0;
        for (int i = 0; i < 4; i++) p.user_mul[i] = (mode == 0) ? 1.f : 0.f;
        p.output_color = mode;
        p.output_bps = 16;
        p.user_flip = -1;
        p.user_black = -1;
        p.user_sat = -1;
        p.no_auto_bright = 1;
        p.no_auto_scale = 0;
        p.auto_bright_thr = LIBRAW_DEFAULT_AUTO_BRIGHTNESS_THRESHOLD;
        p.adjust_maximum_thr = (mode == 0) ? 0.f : .75f;
        p.bright = 1;
        p.highlight = 0;
        p.exp_correc = -1;
        p.exp_shift = 1;
        p.exp_preser = 0;
        p.gamm[0] = 1;
        p.gamm[1] = 1;
        p.aber[0] = 1;
        p.aber[2] = 1;
    }

    bool prepare_raw_view(
        const unsigned short** image_data, size_t* image_pixels,
        const unsigned short** curve_ptr,
        unsigned* out_h, unsigned* out_w, unsigned* out_colors,
        long long* out_soff, long long* out_rstep, long long* out_cstep,
        int* error)
    {
        int w = 0, h = 0, colors = 0, bps = 0;
        get_mem_image_format(&w, &h, &colors, &bps);
        if (bps != 16 || w <= 0 || h <= 0 || colors <= 0 || !imgdata.image) {
            *error = LIBRAW_UNSPECIFIED_ERROR;
            return false;
        }
        if ((imgdata.progress_flags & LIBRAW_PROGRESS_THUMB_MASK) < LIBRAW_PROGRESS_PRE_INTERPOLATE) {
            *error = LIBRAW_OUT_OF_ORDER_CALL;
            return false;
        }
        auto& S = imgdata.sizes;
        auto& O = imgdata.params;
        if (libraw_internal_data.output_data.histogram) {
            const int t_white = 0x2000;
            gamma_curve(O.gamm[0], O.gamm[1], 2, int((t_white << 3) / O.bright));
        }
        const unsigned s_iheight = S.iheight;
        const unsigned s_iwidth = S.iwidth;
        const unsigned s_width = S.width;
        const unsigned s_height = S.height;
        S.iheight = S.height;
        S.iwidth = S.width;
        if (S.flip & 4) {
            std::swap(S.height, S.width);
        }
        const long long soff = flip_index(0, 0);
        const long long cstep = static_cast<long long>(flip_index(0, 1)) - soff;
        const long long rstep = static_cast<long long>(flip_index(1, 0)) - soff;
        const unsigned final_h = S.height;
        const unsigned final_w = S.width;
        S.iheight = s_iheight;
        S.iwidth = s_iwidth;
        S.width = s_width;
        S.height = s_height;

        if (static_cast<int>(final_w) != w || static_cast<int>(final_h) != h) {
            *error = LIBRAW_UNSPECIFIED_ERROR;
            return false;
        }
        *image_data = &imgdata.image[0][0];
        *image_pixels = static_cast<size_t>(s_height) * static_cast<size_t>(s_width);
        *curve_ptr = imgdata.color.curve;
        *out_h = final_h;
        *out_w = final_w;
        *out_colors = static_cast<unsigned>(colors);
        *out_soff = soff;
        *out_rstep = rstep;
        *out_cstep = cstep;
        return true;
    }
};
extern "C" {
const char* gr_version() { return LibRaw::version(); }
const char* gr_error(int code) { return libraw_strerror(code); }
void* gr_open(const void* path, GrainyMeta* meta, int* error) {
    GrainyRaw* raw=nullptr;
    try {
        raw=new GrainyRaw;
        raw->imgdata.rawparams.max_raw_memory_mb=1024;
#ifdef _WIN32
        *error=raw->open_file(static_cast<const wchar_t*>(path));
#else
        *error=raw->open_file(static_cast<const char*>(path));
#endif
        if(!*error)*error=raw->unpack();
        if(*error){delete raw;return nullptr;}
        raw->metadata(meta);return raw;
    } catch (const std::bad_alloc&) {delete raw;*error=LIBRAW_UNSUFFICIENT_MEMORY;return nullptr;}
      catch (...) {delete raw;*error=LIBRAW_UNSPECIFIED_ERROR;return nullptr;}
}
void gr_close(void* handle) { delete static_cast<GrainyRaw*>(handle); }
void gr_free_image(void* image) { LibRaw::dcraw_clear_mem(static_cast<libraw_processed_image_t*>(image)); }
void* gr_extract_thumb(
    const void* path, int* is_jpeg, const unsigned char** data, unsigned* data_size,
    unsigned* w, unsigned* h, unsigned* colors, unsigned* bits,
    int* flip, unsigned* full_w, unsigned* full_h, int* error
) {
    GrainyRaw* raw = nullptr;
    try {
        raw = new GrainyRaw;
        raw->imgdata.rawparams.max_raw_memory_mb = 256;
#ifdef _WIN32
        *error = raw->open_file(static_cast<const wchar_t*>(path));
#else
        *error = raw->open_file(static_cast<const char*>(path));
#endif
        if (!*error) *error = raw->unpack_thumb();
        if (*error) { delete raw; return nullptr; }
        auto image = raw->dcraw_make_mem_thumb(error);
        if (!image) { delete raw; return nullptr; }
        if (image->data_size == 0 || image->data_size > 64U * 1024U * 1024U) {
            LibRaw::dcraw_clear_mem(image);
            delete raw;
            *error = LIBRAW_UNSUFFICIENT_MEMORY;
            return nullptr;
        }
        *flip = raw->imgdata.sizes.flip;
        unsigned rw = raw->imgdata.sizes.width ? raw->imgdata.sizes.width : raw->imgdata.sizes.iwidth;
        unsigned rh = raw->imgdata.sizes.height ? raw->imgdata.sizes.height : raw->imgdata.sizes.iheight;
        if ((*flip & 4) != 0) {
            *full_w = rh;
            *full_h = rw;
        } else {
            *full_w = rw;
            *full_h = rh;
        }
        *is_jpeg = (image->type == LIBRAW_IMAGE_JPEG) ? 1 : 0;
        *data = image->data;
        *data_size = image->data_size;
        *w = image->width;
        *h = image->height;
        *colors = image->colors;
        *bits = image->bits;
        delete raw;
        return image;
    } catch (const std::bad_alloc&) { delete raw; *error = LIBRAW_UNSUFFICIENT_MEMORY; return nullptr; }
      catch (...) { delete raw; *error = LIBRAW_UNSPECIFIED_ERROR; return nullptr; }
}
void* gr_process(void* handle,int mode,int half,const unsigned short** pixels,unsigned* h,unsigned* w,unsigned* channels,int* error) {
    try {
        auto raw=static_cast<GrainyRaw*>(handle);
        raw->configure_params(mode, half);
        *error=raw->dcraw_process();if(*error)return nullptr;
        auto image=raw->dcraw_make_mem_image(error);if(!image)return nullptr;
        if(image->type!=LIBRAW_IMAGE_BITMAP||image->bits!=16||image->width==0||image->height==0||(image->colors!=1&&image->colors!=3)){LibRaw::dcraw_clear_mem(image);*error=LIBRAW_UNSPECIFIED_ERROR;return nullptr;}
        const size_t pixels_count = static_cast<size_t>(image->height) * static_cast<size_t>(image->width);
        const size_t expected_bytes = pixels_count * static_cast<size_t>(image->colors) * sizeof(unsigned short);
        if(pixels_count / static_cast<size_t>(image->height) != static_cast<size_t>(image->width) ||
           expected_bytes != static_cast<size_t>(image->data_size)) {
            LibRaw::dcraw_clear_mem(image);*error=LIBRAW_UNSPECIFIED_ERROR;return nullptr;
        }
        *h=image->height;*w=image->width;*channels=image->colors;
        *pixels=reinterpret_cast<const unsigned short*>(image->data);return image;
    } catch(const std::bad_alloc&){*error=LIBRAW_UNSUFFICIENT_MEMORY;return nullptr;}
      catch(...){*error=LIBRAW_UNSPECIFIED_ERROR;return nullptr;}
}
int gr_process_raw(
    void* handle, int mode, int half,
    const unsigned short** image_data, size_t* image_pixels,
    const unsigned short** curve_ptr,
    unsigned* h, unsigned* w, unsigned* channels,
    long long* soff, long long* rstep, long long* cstep,
    int* error)
{
    try {
        auto raw = static_cast<GrainyRaw*>(handle);
        raw->configure_params(mode, half);
        *error = raw->dcraw_process();
        if (*error) return 0;
        return raw->prepare_raw_view(
            image_data, image_pixels, curve_ptr, h, w, channels, soff, rstep, cstep, error) ? 1 : 0;
    } catch (const std::bad_alloc&) { *error = LIBRAW_UNSUFFICIENT_MEMORY; return 0; }
      catch (...) { *error = LIBRAW_UNSPECIFIED_ERROR; return 0; }
}
} // extern "C"

// Profiles are serialised once and reopened per thread with an isolated cmsContext,
// matching imagecodecs.cms_profile's ICC fixed-point quantisation before native_color creates its float transform.
namespace {
struct ProPhotoSrgbProfiles {
    unsigned char ab[4096], bb[4096];
    cmsUInt32Number al = 0, bl = 0;
    bool ok = false;
    ProPhotoSrgbProfiles() {
        cmsContext ctx = cmsCreateContext(nullptr, nullptr);
        if (!ctx) return;
        cmsCIExyY d50 = {.3457, .3585, 1.};
        cmsCIExyYTRIPLE pro = {{.7347, .2653, 1.}, {.1596, .8404, 1.}, {.0366, .0001, 1.}};
        cmsCIExyY d65 = {.3127, .3290, 1.};
        cmsCIExyYTRIPLE srgb = {{.64, .33, 1.}, {.30, .60, 1.}, {.15, .06, 1.}};
        cmsToneCurve* curve = cmsBuildGamma(ctx, 1.);
        if (!curve) {
            cmsDeleteContext(ctx);
            return;
        }
        cmsToneCurve* curves[] = {curve, curve, curve};
        auto a = cmsCreateRGBProfileTHR(ctx, &d50, &pro, curves);
        auto b = cmsCreateRGBProfileTHR(ctx, &d65, &srgb, curves);
        cmsFreeToneCurve(curve);
        if (a && b) {
            al = sizeof(ab);
            bl = sizeof(bb);
            ok = cmsSaveProfileToMem(a, ab, &al) && cmsSaveProfileToMem(b, bb, &bl);
        }
        if (a) cmsCloseProfile(a);
        if (b) cmsCloseProfile(b);
        cmsDeleteContext(ctx);
    }
};

struct ProPhotoSrgbTransform {
    cmsContext ctx = nullptr;
    cmsHTRANSFORM transform = nullptr;
    ProPhotoSrgbTransform() {
        static const ProPhotoSrgbProfiles profiles;
        if (!profiles.ok) return;
        ctx = cmsCreateContext(nullptr, nullptr);
        if (!ctx) return;
        auto a = cmsOpenProfileFromMemTHR(ctx, profiles.ab, profiles.al);
        auto b = cmsOpenProfileFromMemTHR(ctx, profiles.bb, profiles.bl);
        if (a && b) {
            transform = cmsCreateTransformTHR(ctx, a, TYPE_RGB_FLT, b, TYPE_RGB_FLT, 1, cmsFLAGS_NOCACHE);
        }
        if (a) cmsCloseProfile(a);
        if (b) cmsCloseProfile(b);
    }
    ~ProPhotoSrgbTransform() {
        if (transform) cmsDeleteTransform(transform);
        if (ctx) cmsDeleteContext(ctx);
    }
};
} // namespace

extern "C" int gr_prophoto_srgb(const float* input, float* output, unsigned count) {
    thread_local ProPhotoSrgbTransform cached;
    if (!cached.transform) return 1;
    cmsDoTransform(cached.transform, input, output, count);
    return 0;
}
