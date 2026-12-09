use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Other,
    Photo,
    RawPhoto,
    Video,
    ProVideo,
    Sequence,
    Audio,
}

impl MediaKind {
    pub fn from_extension(ext: &str) -> Self {
        match ext.to_ascii_lowercase().as_str() {
            // Camera RAW photo formats
            "arw" | "srf" | "sr2" | "nef" | "nrw" | "cr2" | "cr3" | "crw" | "dng" | "raf"
            | "orf" | "rw2" | "pef" | "srw" | "iiq" | "3fr" | "fff" | "erf" | "kdc" | "dcr"
            | "mrw" | "x3f" | "rwl" | "mos" | "mef" => Self::RawPhoto,

            // Standard & modern photo formats
            "jpg" | "jpeg" | "png" | "webp" | "tif" | "tiff" | "bmp" | "gif" | "heic" | "heif"
            | "avif" | "jxl" | "psd" | "exr" | "dpx" => Self::Photo,

            // Pro cinema / RAW video formats (R3D & Nikon N-RAW .NEV natively supported by R3D SDK v9.2)
            "r3d" | "nev" | "braw" | "crm" | "ari" | "arx" | "mxf" | "mxf_op1a" => Self::ProVideo,

            // General & pro container video formats (MOV can contain ProRes / ProRes RAW)
            "mov" | "mp4" | "m4v" | "mkv" | "avi" | "mts" | "m2ts" | "ts" | "webm" | "wmv"
            | "mpg" | "mpeg" | "flv" | "3gp" | "insv" | "lrv" => Self::Video,

            // Audio
            "wav" | "aiff" | "aif" | "flac" | "mp3" | "aac" | "m4a" | "ogg" | "bwf" => Self::Audio,

            _ => Self::Other,
        }
    }

    pub fn is_visual_media(self) -> bool {
        matches!(
            self,
            Self::Photo | Self::RawPhoto | Self::Video | Self::ProVideo | Self::Sequence
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dur: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cam: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exif: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameItem {
    pub name: String,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SequenceInfo {
    pub start_frame: u64,
    pub end_frame: u64,
    pub frame_count: usize,
    pub missing_frames: usize,
    pub first_file: String,
    pub kind_label: String, // e.g. "DNG SEQ", "EXR SEQ", "R3D CLIP"
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub frames: Vec<FrameItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub size: u64,
    pub mtime: i64,
    pub ext: String,
    pub kind: MediaKind,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,

    /// Number of horizontal frames packed inside `thumb` (1 = normal image, >1 = hover scrub sprite strip)
    #[serde(default = "default_one", skip_serializing_if = "is_one")]
    pub thumb_frames: u8,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<MediaMeta>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<SequenceInfo>,

    /// Layer-1 exact binary duplicate hash (populated only for files colliding with >=1 other file)
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fhash: Option<String>,

    /// Layer-2 visual perceptual hashes (64-bit DCT pHash hex per frame; 1 for photo, 1..6 for video/seq)
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub vhash: Vec<String>,

    /// Internal source path(s) used only during decoding, never serialized into HTML
    #[serde(skip)]
    pub abs_path: std::path::PathBuf,

    /// Representative sample frame paths for image sequences (first / mid / last)
    #[serde(skip)]
    pub sample_paths: Vec<std::path::PathBuf>,

    /// Internal flag: skip thumbnail decoding for non-sampled interior frames of huge (>= threshold) image sequences
    #[serde(skip)]
    pub skip_thumb: bool,
}

fn default_one() -> u8 {
    1
}

fn is_one(v: &u8) -> bool {
    *v <= 1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirEntry {
    pub id: usize,
    pub parent: Option<usize>,
    pub name: String,
    /// Forward-slash relative path from root ("" for root)
    pub rel: String,
    pub mtime: i64,
    pub direct_size: u64,
    pub tree_size: u64,
    pub direct_files: usize,
    pub tree_files: usize,
    pub subdirs: Vec<usize>,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaStats {
    pub photos: usize,
    pub raw_photos: usize,
    pub videos: usize,
    pub pro_videos: usize,
    pub sequences: usize,
    pub audio: usize,
    pub other: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotPayload {
    pub app_name: String,
    pub app_version: String,
    pub title: String,
    pub generated_at: String,
    pub source_root: String,
    pub link_files: bool,
    pub link_root: String,
    pub thumb_storage: String,
    #[serde(default)]
    pub similarity_mode: String,
    pub total_dirs: usize,
    pub total_files: usize,
    pub total_size: u64,
    pub stats: MediaStats,
    pub dirs: Vec<DirEntry>,
}
