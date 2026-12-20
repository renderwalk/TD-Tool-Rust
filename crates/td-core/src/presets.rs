use serde::{Deserialize, Serialize};

use crate::color_engine::ColorViewTransform;
use crate::renamer::{Separator, SortOrder};
use crate::sync::SyncBackend;
use crate::transcoder::{
    AudioOption, FrameRatePreset, ImageOutputFormat, ReviewDeliveryOptions, ScalePreset,
    TranscodeMode, VideoPreset,
};
use crate::viewer::PreviewScale;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPreset {
    pub name: String,
    pub use_rsync: bool,
    pub delete_extraneous: bool,
    pub dry_run: bool,
    pub preserve_timestamps: bool,
    pub mac_extended_attrs: bool,
    #[serde(default = "default_true")]
    pub verify_checksums: bool,
    #[serde(default = "default_true")]
    pub resume_partial: bool,
    #[serde(default = "default_true")]
    pub recoverable_delete: bool,
    pub exclude_patterns: String,
    pub extra_rsync_args: String,
}

impl SyncPreset {
    pub fn backend(&self) -> SyncBackend {
        if self.use_rsync {
            SyncBackend::Rsync
        } else {
            SyncBackend::BuiltIn
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenamerPreset {
    pub name: String,
    pub copy_to_dest: bool,
    pub use_existing: bool,
    pub new_name: String,
    pub start_num: String,
    pub step: String,
    pub padding: String,
    pub separator: Separator,
    pub prefix: String,
    pub suffix: String,
    pub find: String,
    pub replace: String,
    pub use_regex: bool,
    pub extension_filter: String,
    pub include_hidden: bool,
    pub sort_order: SortOrder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscoderPreset {
    pub name: String,
    pub mode: TranscodeMode,
    pub video_preset: VideoPreset,
    pub crf: String,
    pub audio: AudioOption,
    pub scale: ScalePreset,
    pub fps: FrameRatePreset,
    pub exr_srgb_gamma: bool,
    pub extra_ffmpeg_args: String,
    pub image_format: ImageOutputFormat,
    pub jpeg_quality: String,
    pub overwrite: bool,
    #[serde(default)]
    pub review: ReviewDeliveryOptions,
}

fn default_gamma() -> f32 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewerPreset {
    pub name: String,
    pub fps: f64,
    pub loop_playback: bool,
    pub preview_scale: PreviewScale,
    #[serde(default)]
    pub exposure_ev: f32,
    #[serde(default = "default_gamma")]
    pub gamma: f32,
    #[serde(default)]
    pub color_transform: ColorViewTransform,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthCheckPreset {
    pub name: String,
    pub check_missing: bool,
    pub check_duplicates: bool,
    pub check_corrupt: bool,
    pub check_consistency: bool,
    pub check_black: bool,
    pub check_frozen: bool,
    pub black_threshold: f32,
    pub frozen_threshold: f32,
}

/// Unified per-tab presets store persisted in `AppConfig` (and reusable by the Flow tab).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PresetStore {
    pub sync: Vec<SyncPreset>,
    pub renamer: Vec<RenamerPreset>,
    pub transcoder: Vec<TranscoderPreset>,
    pub viewer: Vec<ViewerPreset>,
    pub health_check: Vec<HealthCheckPreset>,
}

impl Default for PresetStore {
    fn default() -> Self {
        Self {
            sync: default_sync_presets(),
            renamer: default_renamer_presets(),
            transcoder: default_transcoder_presets(),
            viewer: default_viewer_presets(),
            health_check: default_health_check_presets(),
        }
    }
}

impl PresetStore {
    pub fn ensure_defaults(&mut self) {
        if self.sync.is_empty() {
            self.sync = default_sync_presets();
        }
        if self.renamer.is_empty() {
            self.renamer = default_renamer_presets();
        }
        if self.transcoder.is_empty() {
            self.transcoder = default_transcoder_presets();
        }
        if self.viewer.is_empty() {
            self.viewer = default_viewer_presets();
        }
        if self.health_check.is_empty() {
            self.health_check = default_health_check_presets();
        }
    }
}

pub fn default_sync_presets() -> Vec<SyncPreset> {
    vec![
        SyncPreset {
            name: "Safe Backup (XXH3 Verified)".into(),
            use_rsync: false,
            delete_extraneous: false,
            dry_run: false,
            preserve_timestamps: true,
            mac_extended_attrs: false,
            verify_checksums: true,
            resume_partial: true,
            recoverable_delete: true,
            exclude_patterns: ".DS_Store, Thumbs.db".into(),
            extra_rsync_args: String::new(),
        },
        SyncPreset {
            name: "Exact Mirror (--delete + Quarantine)".into(),
            use_rsync: false,
            delete_extraneous: true,
            dry_run: false,
            preserve_timestamps: true,
            mac_extended_attrs: false,
            verify_checksums: true,
            resume_partial: true,
            recoverable_delete: true,
            exclude_patterns: ".DS_Store, Thumbs.db".into(),
            extra_rsync_args: String::new(),
        },
        SyncPreset {
            name: "Dry-Run Audit".into(),
            use_rsync: false,
            delete_extraneous: true,
            dry_run: true,
            preserve_timestamps: true,
            mac_extended_attrs: false,
            verify_checksums: false,
            resume_partial: true,
            recoverable_delete: true,
            exclude_patterns: ".DS_Store, Thumbs.db".into(),
            extra_rsync_args: String::new(),
        },
    ]
}

pub fn default_renamer_presets() -> Vec<RenamerPreset> {
    vec![
        RenamerPreset {
            name: "VFX 4-Digit (1001)".into(),
            copy_to_dest: false,
            use_existing: false,
            new_name: "sh010".into(),
            start_num: "1001".into(),
            step: "1".into(),
            padding: "4".into(),
            separator: Separator::Underscore,
            prefix: String::new(),
            suffix: String::new(),
            find: String::new(),
            replace: String::new(),
            use_regex: false,
            extension_filter: "exr, png".into(),
            include_hidden: false,
            sort_order: SortOrder::NaturalAsc,
        },
        RenamerPreset {
            name: "Standard 4-Digit (0001)".into(),
            copy_to_dest: false,
            use_existing: false,
            new_name: "render".into(),
            start_num: "1".into(),
            step: "1".into(),
            padding: "4".into(),
            separator: Separator::Underscore,
            prefix: String::new(),
            suffix: String::new(),
            find: String::new(),
            replace: String::new(),
            use_regex: false,
            extension_filter: String::new(),
            include_hidden: false,
            sort_order: SortOrder::NaturalAsc,
        },
        RenamerPreset {
            name: "Add _final Suffix".into(),
            copy_to_dest: false,
            use_existing: true,
            new_name: String::new(),
            start_num: "1".into(),
            step: "1".into(),
            padding: "4".into(),
            separator: Separator::Underscore,
            prefix: String::new(),
            suffix: "_final".into(),
            find: String::new(),
            replace: String::new(),
            use_regex: false,
            extension_filter: String::new(),
            include_hidden: false,
            sort_order: SortOrder::NaturalAsc,
        },
    ]
}

pub fn default_transcoder_presets() -> Vec<TranscoderPreset> {
    vec![
        TranscoderPreset {
            name: "Client Review MP4 (Burn-in + Slate)".into(),
            mode: TranscodeMode::VideoToVideo,
            video_preset: VideoPreset::Mp4H264,
            crf: "18".into(),
            audio: AudioOption::Aac192k,
            scale: ScalePreset::Hd1080p,
            fps: FrameRatePreset::Fps24,
            exr_srgb_gamma: true,
            extra_ffmpeg_args: String::new(),
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality: "90".into(),
            overwrite: true,
            review: ReviewDeliveryOptions {
                burnin_enabled: true,
                slate_enabled: true,
                watermark_enabled: true,
                ..Default::default()
            },
        },
        TranscoderPreset {
            name: "ProRes -> Client MP4 H.264".into(),
            mode: TranscodeMode::VideoToVideo,
            video_preset: VideoPreset::Mp4H264,
            crf: "18".into(),
            audio: AudioOption::Aac192k,
            scale: ScalePreset::Original,
            fps: FrameRatePreset::Fps24,
            exr_srgb_gamma: true,
            extra_ffmpeg_args: String::new(),
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality: "90".into(),
            overwrite: false,
            review: ReviewDeliveryOptions::default(),
        },
        TranscoderPreset {
            name: "ProRes -> MP4 H.265 (HEVC)".into(),
            mode: TranscodeMode::VideoToVideo,
            video_preset: VideoPreset::Mp4H265,
            crf: "20".into(),
            audio: AudioOption::Aac192k,
            scale: ScalePreset::Original,
            fps: FrameRatePreset::Fps24,
            exr_srgb_gamma: true,
            extra_ffmpeg_args: String::new(),
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality: "90".into(),
            overwrite: false,
            review: ReviewDeliveryOptions::default(),
        },
        TranscoderPreset {
            name: "EXR Seq -> 24fps H.264".into(),
            mode: TranscodeMode::ImageSequenceToVideo,
            video_preset: VideoPreset::Mp4H264,
            crf: "18".into(),
            audio: AudioOption::Strip,
            scale: ScalePreset::Hd1080p,
            fps: FrameRatePreset::Fps24,
            exr_srgb_gamma: true,
            extra_ffmpeg_args: String::new(),
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality: "90".into(),
            overwrite: false,
            review: ReviewDeliveryOptions::default(),
        },
        TranscoderPreset {
            name: "Images -> JPEG Q90".into(),
            mode: TranscodeMode::ImageToImage,
            video_preset: VideoPreset::Mp4H264,
            crf: "18".into(),
            audio: AudioOption::Strip,
            scale: ScalePreset::Original,
            fps: FrameRatePreset::Fps24,
            exr_srgb_gamma: false,
            extra_ffmpeg_args: String::new(),
            image_format: ImageOutputFormat::Jpeg,
            jpeg_quality: "90".into(),
            overwrite: false,
            review: ReviewDeliveryOptions::default(),
        },
    ]
}

pub fn default_viewer_presets() -> Vec<ViewerPreset> {
    vec![
        ViewerPreset {
            name: "Film 24fps (1080p)".into(),
            fps: 24.0,
            loop_playback: true,
            preview_scale: PreviewScale::Fit1080p,
            exposure_ev: 0.0,
            gamma: 1.0,
            color_transform: ColorViewTransform::Bypass,
        },
        ViewerPreset {
            name: "EXR ACES Filmic (24fps)".into(),
            fps: 24.0,
            loop_playback: true,
            preview_scale: PreviewScale::Fit1080p,
            exposure_ev: 0.0,
            gamma: 1.0,
            color_transform: ColorViewTransform::AcesFilmic,
        },
        ViewerPreset {
            name: "EXR AgX (24fps)".into(),
            fps: 24.0,
            loop_playback: true,
            preview_scale: PreviewScale::Fit1080p,
            exposure_ev: 0.0,
            gamma: 1.0,
            color_transform: ColorViewTransform::Agx,
        },
        ViewerPreset {
            name: "Broadcast 29.97 (720p Fast)".into(),
            fps: 30000.0 / 1001.0,
            loop_playback: true,
            preview_scale: PreviewScale::Fast720p,
            exposure_ev: 0.0,
            gamma: 1.0,
            color_transform: ColorViewTransform::Bypass,
        },
    ]
}

pub fn default_health_check_presets() -> Vec<HealthCheckPreset> {
    vec![
        HealthCheckPreset {
            name: "Strict VFX Audit".into(),
            check_missing: true,
            check_duplicates: true,
            check_corrupt: true,
            check_consistency: true,
            check_black: true,
            check_frozen: true,
            black_threshold: 0.004,
            frozen_threshold: 0.0005,
        },
        HealthCheckPreset {
            name: "Fast Gap & Corrupt Scan".into(),
            check_missing: true,
            check_duplicates: true,
            check_corrupt: true,
            check_consistency: true,
            check_black: false,
            check_frozen: false,
            black_threshold: 0.004,
            frozen_threshold: 0.0005,
        },
        HealthCheckPreset {
            name: "Black & Frozen Check".into(),
            check_missing: true,
            check_duplicates: false,
            check_corrupt: true,
            check_consistency: false,
            check_black: true,
            check_frozen: true,
            black_threshold: 0.008,
            frozen_threshold: 0.001,
        },
    ]
}
