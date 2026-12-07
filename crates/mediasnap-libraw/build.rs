use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let libraw_dir = manifest_dir
        .join("..")
        .join("..")
        .join("third_party")
        .join("LibRaw");

    println!("cargo:rerun-if-changed=csrc/bridge.cpp");
    println!("cargo:rerun-if-changed=build.rs");

    let sources = [
        "src/libraw_datastream.cpp",
        "src/libraw_c_api.cpp",
        "src/tables/cameralist.cpp",
        "src/tables/colorconst.cpp",
        "src/tables/colordata.cpp",
        "src/tables/wblists.cpp",
        "src/decoders/canon_600.cpp",
        "src/decoders/crx.cpp",
        "src/decoders/decoders_dcraw.cpp",
        "src/decoders/decoders_libraw.cpp",
        "src/decoders/decoders_libraw_dcrdefs.cpp",
        "src/decoders/dng.cpp",
        "src/decoders/fp_dng.cpp",
        "src/decoders/fuji_compressed.cpp",
        "src/decoders/generic.cpp",
        "src/decoders/kodak_decoders.cpp",
        "src/decoders/load_mfbacks.cpp",
        "src/decoders/olympus14.cpp",
        "src/decoders/pana8.cpp",
        "src/decoders/smal.cpp",
        "src/decoders/sonycc.cpp",
        "src/decoders/unpack.cpp",
        "src/decoders/unpack_thumb.cpp",
        "src/decompressors/losslessjpeg.cpp",
        "src/demosaic/aahd_demosaic.cpp",
        "src/demosaic/ahd_demosaic.cpp",
        "src/demosaic/dcb_demosaic.cpp",
        "src/demosaic/dht_demosaic.cpp",
        "src/demosaic/misc_demosaic.cpp",
        "src/demosaic/xtrans_demosaic.cpp",
        "src/integration/dngsdk_glue.cpp",
        "src/integration/rawspeed_glue.cpp",
        "src/metadata/adobepano.cpp",
        "src/metadata/canon.cpp",
        "src/metadata/ciff.cpp",
        "src/metadata/cr3_parser.cpp",
        "src/metadata/epson.cpp",
        "src/metadata/exif_gps.cpp",
        "src/metadata/fuji.cpp",
        "src/metadata/hasselblad_model.cpp",
        "src/metadata/identify.cpp",
        "src/metadata/identify_tools.cpp",
        "src/metadata/kodak.cpp",
        "src/metadata/leica.cpp",
        "src/metadata/makernotes.cpp",
        "src/metadata/mediumformat.cpp",
        "src/metadata/minolta.cpp",
        "src/metadata/misc_parsers.cpp",
        "src/metadata/nikon.cpp",
        "src/metadata/normalize_model.cpp",
        "src/metadata/olympus.cpp",
        "src/metadata/p1.cpp",
        "src/metadata/pentax.cpp",
        "src/metadata/samsung.cpp",
        "src/metadata/sony.cpp",
        "src/metadata/tiff.cpp",
        "src/postprocessing/aspect_ratio.cpp",
        "src/postprocessing/dcraw_process.cpp",
        "src/postprocessing/mem_image.cpp",
        "src/postprocessing/postprocessing_aux.cpp",
        "src/postprocessing/postprocessing_utils.cpp",
        "src/postprocessing/postprocessing_utils_dcrdefs.cpp",
        "src/preprocessing/ext_preprocess.cpp",
        "src/preprocessing/raw2image.cpp",
        "src/preprocessing/subtract_black.cpp",
        "src/utils/curves.cpp",
        "src/utils/decoder_info.cpp",
        "src/utils/init_close_utils.cpp",
        "src/utils/open.cpp",
        "src/utils/phaseone_processing.cpp",
        "src/utils/read_utils.cpp",
        "src/utils/thumb_utils.cpp",
        "src/utils/utils_dcraw.cpp",
        "src/utils/utils_libraw.cpp",
        "src/write/apply_profile.cpp",
        "src/write/file_write.cpp",
        "src/write/tiff_writer.cpp",
        "src/x3f/x3f_parse_process.cpp",
        "src/x3f/x3f_utils_patched.cpp",
    ];

    let mut build = cc::Build::new();
    build.cpp(true);
    build.include(&libraw_dir);
    build.define("LIBRAW_NODLL", None);
    build.warnings(false);

    let compiler = build.get_compiler();
    if compiler.is_like_msvc() {
        build.static_crt(true);
        build.define("WIN32", None);
        build.define("_CRT_SECURE_NO_WARNINGS", None);
        build.flag("/EHsc");
        build.flag("/O2");
        build.flag("/W0");
    } else {
        build.flag("-O2");
        build.flag("-w");
    }

    for rel in sources {
        let p = libraw_dir.join(rel);
        if p.exists() {
            build.file(p);
        }
    }
    build.file(manifest_dir.join("csrc/bridge.cpp"));

    build.compile("mediasnap_libraw");

    #[cfg(target_os = "windows")]
    println!("cargo:rustc-link-lib=ws2_32");
}
