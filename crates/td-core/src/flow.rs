use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::health_check::{HealthCheckOptions, run_health_check};
use crate::project_os::{configure_blender_project_file, generate_texture_file};
use crate::renamer::{RenameConfig, RenameMode, execute_rename, plan_rename};
use crate::render_queue::{
    JobStatus, RenderEvent, RenderJob, RenderMode, RendererKind, run_render_queue,
};
use crate::sync::{SyncEvent, SyncOptions, run_sync};
use crate::transcoder::{
    TranscodeEvent, TranscodeInput, TranscodeJob, TranscodeJobStatus, compute_output_path,
    default_delivery_specs, detect_ffmpeg_executable, detect_image_sequences, run_transcode_batch,
    validate_delivery_spec,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowStepKind {
    CreateProject {
        template_name: String,
        project_name: String,
        parent_dir: String,
        configure_blend: bool,
        generate_default_texture: bool,
    },
    RenderScene {
        renderer: RendererKind,
        scene_file: String,
        flag_preset_name: String,
        output_dir_override: String,
        frame_start: Option<i32>,
        frame_end: Option<i32>,
        skip_verified: bool,
        max_retries: u32,
    },
    HealthCheck {
        preset_name: String,
        folder_override: String,
        fail_on_issues: bool,
    },
    TranscodeMedia {
        preset_name: String,
        input_override: String,
        output_dir_override: String,
    },
    RenameSequence {
        preset_name: String,
        folder_override: String,
    },
    SyncFolder {
        preset_name: String,
        source_override: String,
        target_dir: String,
        extra_targets: Vec<String>,
    },
    ValidateDelivery {
        spec_name: String,
        file_override: String,
    },
}

impl FlowStepKind {
    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::CreateProject { .. } => "Project Builder",
            Self::RenderScene { .. } => "Render Queue",
            Self::HealthCheck { .. } => "Health Checker",
            Self::TranscodeMedia { .. } => "Transcoder",
            Self::RenameSequence { .. } => "Sequence Renamer",
            Self::SyncFolder { .. } => "Folder Sync",
            Self::ValidateDelivery { .. } => "Delivery Spec Validator",
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::CreateProject {
                template_name,
                project_name,
                ..
            } => format!("Template '{template_name}' -> {project_name}"),
            Self::RenderScene {
                renderer,
                flag_preset_name,
                scene_file,
                ..
            } => {
                let sc = if scene_file.is_empty() {
                    "(chained / set scene)"
                } else {
                    scene_file
                };
                format!("{} · Preset '{flag_preset_name}' · {sc}", renderer.short_label())
            }
            Self::HealthCheck {
                preset_name,
                folder_override,
                ..
            } => {
                let src = if folder_override.is_empty() {
                    "(from previous step)"
                } else {
                    folder_override
                };
                format!("Preset '{preset_name}' · {src}")
            }
            Self::TranscodeMedia {
                preset_name,
                input_override,
                ..
            } => {
                let src = if input_override.is_empty() {
                    "(from previous step)"
                } else {
                    input_override
                };
                format!("Preset '{preset_name}' · {src}")
            }
            Self::RenameSequence {
                preset_name,
                folder_override,
            } => {
                let src = if folder_override.is_empty() {
                    "(from previous step)"
                } else {
                    folder_override
                };
                format!("Preset '{preset_name}' · {src}")
            }
            Self::SyncFolder {
                preset_name,
                target_dir,
                extra_targets,
                ..
            } => {
                let tgt = if target_dir.is_empty() {
                    "(set target)"
                } else {
                    target_dir
                };
                if extra_targets.is_empty() {
                    format!("Preset '{preset_name}' -> {tgt}")
                } else {
                    format!(
                        "Preset '{preset_name}' -> {tgt} (+{} mirror(s))",
                        extra_targets.len()
                    )
                }
            }
            Self::ValidateDelivery { spec_name, .. } => format!("Spec '{spec_name}'"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowStep {
    pub id: u64,
    pub label: String,
    pub enabled: bool,
    pub kind: FlowStepKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowWorkflow {
    pub name: String,
    pub description: String,
    pub steps: Vec<FlowStep>,
}

/// Built-in Automator-style workflow presets matching real studio pipelines.
pub fn default_workflows() -> Vec<FlowWorkflow> {
    vec![
        FlowWorkflow {
            name: "Render -> Audit -> Review MP4 -> Sync".into(),
            description: "Render scene, verify sequence health, compile client review MP4, and mirror to delivery folder.".into(),
            steps: vec![
                FlowStep {
                    id: 1,
                    label: "Render Scene".into(),
                    enabled: true,
                    kind: FlowStepKind::RenderScene {
                        renderer: RendererKind::Blender,
                        scene_file: String::new(),
                        flag_preset_name: "Cycles EXR MultiLayer".into(),
                        output_dir_override: String::new(),
                        frame_start: Some(1),
                        frame_end: Some(24),
                        skip_verified: true,
                        max_retries: 2,
                    },
                },
                FlowStep {
                    id: 2,
                    label: "Audit Rendered Sequence".into(),
                    enabled: true,
                    kind: FlowStepKind::HealthCheck {
                        preset_name: "Strict VFX Audit".into(),
                        folder_override: String::new(),
                        fail_on_issues: true,
                    },
                },
                FlowStep {
                    id: 3,
                    label: "Transcode Sequence to Review MP4".into(),
                    enabled: true,
                    kind: FlowStepKind::TranscodeMedia {
                        preset_name: "EXR Seq -> 24fps H.264".into(),
                        input_override: String::new(),
                        output_dir_override: String::new(),
                    },
                },
                FlowStep {
                    id: 4,
                    label: "Sync Delivery to Cloud / NAS".into(),
                    enabled: true,
                    kind: FlowStepKind::SyncFolder {
                        preset_name: "Safe Backup (XXH3 Verified)".into(),
                        source_override: String::new(),
                        target_dir: String::new(),
                        extra_targets: Vec::new(),
                    },
                },
            ],
        },
        FlowWorkflow {
            name: "Project Kickstart + Textures".into(),
            description: "Create project folder structure, configure starter .blend file, and generate starter UV/EXR textures.".into(),
            steps: vec![FlowStep {
                id: 1,
                label: "Build Project & Starter Files".into(),
                enabled: true,
                kind: FlowStepKind::CreateProject {
                    template_name: "3D Project".into(),
                    project_name: "New_Production".into(),
                    parent_dir: String::new(),
                    configure_blend: true,
                    generate_default_texture: true,
                },
            }],
        },
        FlowWorkflow {
            name: "Audit -> Rename -> Delivery Check".into(),
            description: "Check image sequence for errors, rename cleanly, and validate delivery spec.".into(),
            steps: vec![
                FlowStep {
                    id: 1,
                    label: "Sequence Health Check".into(),
                    enabled: true,
                    kind: FlowStepKind::HealthCheck {
                        preset_name: "Fast Gap & Corrupt Scan".into(),
                        folder_override: String::new(),
                        fail_on_issues: true,
                    },
                },
                FlowStep {
                    id: 2,
                    label: "Normalize Sequence Naming".into(),
                    enabled: true,
                    kind: FlowStepKind::RenameSequence {
                        preset_name: "VFX 4-Digit (1001)".into(),
                        folder_override: String::new(),
                    },
                },
                FlowStep {
                    id: 3,
                    label: "Validate Final Delivery".into(),
                    enabled: true,
                    kind: FlowStepKind::ValidateDelivery {
                        spec_name: "Client Review (1080p H.264 MP4)".into(),
                        file_override: String::new(),
                    },
                },
            ],
        },
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowStepStatus {
    Pending,
    Running,
    Completed,
    Failed(String),
    Skipped,
}

impl FlowStepStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Completed => "Done",
            Self::Failed(_) => "Failed",
            Self::Skipped => "Skipped",
        }
    }
}

/// Shared data chained automatically between consecutive steps in a Flow run.
#[derive(Debug, Clone, Default)]
pub struct FlowContext {
    pub project_root: Option<PathBuf>,
    pub active_folder: Option<PathBuf>,
    pub last_video_path: Option<PathBuf>,
    pub vars: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub enum FlowEvent {
    StepStarted { step_id: u64, label: String },
    Log(String),
    StepFinished {
        step_id: u64,
        status: FlowStepStatus,
        elapsed_secs: f64,
    },
    FlowFinished {
        succeeded: bool,
        elapsed_secs: f64,
    },
}

/// Execute an Automator-style vertical Flow workflow sequentially with automatic data chaining.
pub fn run_flow_workflow(
    workflow: FlowWorkflow,
    config: AppConfig,
    cancel: Arc<AtomicBool>,
    tx: Sender<FlowEvent>,
) {
    let flow_started = Instant::now();
    let mut ctx = FlowContext::default();
    let mut all_ok = true;

    let _ = tx.send(FlowEvent::Log(format!(
        "=== Starting Flow: '{}' ({} step(s)) ===",
        workflow.name,
        workflow.steps.len()
    )));

    for step in &workflow.steps {
        if cancel.load(Ordering::Relaxed) {
            let _ = tx.send(FlowEvent::Log("[CANCEL] Flow stopped by user.".into()));
            all_ok = false;
            break;
        }
        if !step.enabled {
            let _ = tx.send(FlowEvent::StepFinished {
                step_id: step.id,
                status: FlowStepStatus::Skipped,
                elapsed_secs: 0.0,
            });
            continue;
        }

        let step_started = Instant::now();
        let _ = tx.send(FlowEvent::StepStarted {
            step_id: step.id,
            label: step.label.clone(),
        });
        let _ = tx.send(FlowEvent::Log(format!(
            "--- [STEP {}] {} ({}) ---",
            step.id,
            step.label,
            step.kind.kind_label()
        )));

        let step_res = execute_flow_step(&step.kind, &config, &mut ctx, &cancel, &tx);
        let elapsed = step_started.elapsed().as_secs_f64();

        match step_res {
            Ok(msg) => {
                let _ = tx.send(FlowEvent::Log(format!("[DONE] {} ({elapsed:.2}s)", msg)));
                let _ = tx.send(FlowEvent::StepFinished {
                    step_id: step.id,
                    status: FlowStepStatus::Completed,
                    elapsed_secs: elapsed,
                });
            }
            Err(err) => {
                let _ = tx.send(FlowEvent::Log(format!("[ERROR] {err}")));
                let _ = tx.send(FlowEvent::StepFinished {
                    step_id: step.id,
                    status: FlowStepStatus::Failed(err),
                    elapsed_secs: elapsed,
                });
                all_ok = false;
                break;
            }
        }
    }

    let _ = tx.send(FlowEvent::FlowFinished {
        succeeded: all_ok,
        elapsed_secs: flow_started.elapsed().as_secs_f64(),
    });
}

fn execute_flow_step(
    kind: &FlowStepKind,
    config: &AppConfig,
    ctx: &mut FlowContext,
    cancel: &Arc<AtomicBool>,
    tx: &Sender<FlowEvent>,
) -> Result<String, String> {
    match kind {
        FlowStepKind::CreateProject {
            template_name,
            project_name,
            parent_dir,
            configure_blend,
            generate_default_texture,
        } => {
            if parent_dir.trim().is_empty() {
                return Err("Set Parent Directory on the CreateProject step first.".into());
            }
            let template = config
                .templates
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(template_name))
                .or_else(|| config.templates.first())
                .ok_or_else(|| "No project folder templates configured".to_string())?;

            let parent = PathBuf::from(parent_dir.trim());
            let name = if project_name.trim().is_empty() {
                "Untitled_Project"
            } else {
                project_name.trim()
            };
            let root = parent.join(name);
            let report = template.create_folders(&root).map_err(|e| e.to_string())?;
            ctx.project_root = Some(root.clone());
            ctx.active_folder = Some(root.join("Render"));

            let mut detail = format!(
                "Created project '{}' ({} folders)",
                root.display(),
                report.created.len()
            );

            if *configure_blend {
                let blender_exe = config.renderer_executables.get(&RendererKind::Blender);
                match configure_blender_project_file(
                    blender_exe.map(PathBuf::as_path),
                    None,
                    &root,
                    name,
                ) {
                    Ok(blend_path) => {
                        let _ = tx.send(FlowEvent::Log(format!(
                            "  Configured {}",
                            blend_path.display()
                        )));
                        detail.push_str(", 1 configured .blend");
                    }
                    Err(e) => {
                        let _ = tx.send(FlowEvent::Log(format!("  [WARN] Starter .blend: {e}")));
                    }
                }
            }

            if *generate_default_texture
                && let Some(tex) = config.texture_templates.first()
            {
                let tex_dir = root.join("Textures");
                if let Ok(p) = generate_texture_file(tex, &tex_dir) {
                    let _ = tx.send(FlowEvent::Log(format!(
                        "  Generated texture {}",
                        p.display()
                    )));
                    detail.push_str(", 1 starter texture");
                }
            }

            Ok(detail)
        }
        FlowStepKind::RenderScene {
            renderer,
            scene_file,
            flag_preset_name,
            output_dir_override,
            frame_start,
            frame_end,
            skip_verified,
            max_retries,
        } => {
            if scene_file.trim().is_empty() {
                return Err("Set Scene File path on the RenderScene step first.".into());
            }
            let exe = config
                .renderer_executables
                .get(renderer)
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "No executable configured for {}. Set it in Render Queue first.",
                        renderer.label()
                    )
                })?;

            let preset = config
                .render_flag_presets
                .iter()
                .find(|p| p.renderer == *renderer && p.name.eq_ignore_ascii_case(flag_preset_name));

            let out_dir = if !output_dir_override.trim().is_empty() {
                Some(PathBuf::from(output_dir_override.trim()))
            } else {
                ctx.active_folder
                    .clone()
                    .or_else(|| config.last_render_output_dir.clone())
            };

            let render_mode = match (frame_start, frame_end) {
                (Some(s), Some(e)) if s == e => RenderMode::SingleFrame(*s),
                (Some(s), Some(e)) => RenderMode::FrameRange {
                    start: *s,
                    end: *e,
                    step: 1,
                },
                _ => RenderMode::Animation,
            };

            let job = RenderJob {
                id: 1,
                renderer: *renderer,
                project_file: PathBuf::from(scene_file.trim()),
                executable: exe,
                render_mode,
                output_dir: out_dir.clone(),
                output_pattern: preset.map(|p| p.output_pattern.clone()).unwrap_or_default(),
                engine: preset.map(|p| p.engine.clone()).unwrap_or_default(),
                extra_args: preset.map(|p| p.flags.clone()).unwrap_or_default(),
                status: JobStatus::Pending,
                elapsed_secs: None,
                skip_verified_frames: *skip_verified,
                max_retries: *max_retries,
                frames_completed: 0,
                frames_skipped: 0,
                frames_total: 0,
            };

            let (rtx, rrx) = mpsc::channel();
            run_render_queue(vec![job], cancel.clone(), rtx);

            let mut final_ok = false;
            let mut fail_msg = String::new();
            for ev in rrx {
                match ev {
                    RenderEvent::Log { line, .. } => {
                        let _ = tx.send(FlowEvent::Log(format!("  {line}")));
                    }
                    RenderEvent::JobFinished { status, .. } => match status {
                        JobStatus::Completed => final_ok = true,
                        JobStatus::Failed { message, .. } => fail_msg = message,
                        JobStatus::Cancelled => fail_msg = "Render cancelled".into(),
                        _ => {}
                    },
                    _ => {}
                }
            }
            if !final_ok {
                return Err(if fail_msg.is_empty() {
                    "Render failed".into()
                } else {
                    fail_msg
                });
            }
            if let Some(d) = out_dir {
                ctx.active_folder = Some(d);
            }
            Ok(format!("Render completed ({})", renderer.label()))
        }
        FlowStepKind::HealthCheck {
            preset_name,
            folder_override,
            fail_on_issues,
        } => {
            let dir = if !folder_override.trim().is_empty() {
                PathBuf::from(folder_override.trim())
            } else {
                ctx.active_folder
                    .clone()
                    .ok_or_else(|| "No sequence folder specified or chained from previous step".to_string())?
            };

            let preset = config
                .presets
                .health_check
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(preset_name));

            let mut opts = HealthCheckOptions {
                directory: dir.clone(),
                ..Default::default()
            };
            if let Some(p) = preset {
                opts.check_missing = p.check_missing;
                opts.check_duplicates = p.check_duplicates;
                opts.check_corrupt = p.check_corrupt;
                opts.check_consistency = p.check_consistency;
                opts.check_black = p.check_black;
                opts.check_frozen = p.check_frozen;
                opts.black_threshold = p.black_threshold;
                opts.frozen_threshold = p.frozen_threshold;
            }

            let report = run_health_check(&opts, cancel.clone(), None).map_err(|e| e.to_string())?;
            ctx.active_folder = Some(dir);

            if !report.is_healthy() && *fail_on_issues {
                return Err(format!(
                    "Health check found {} issue(s) across {} frame(s): {}",
                    report.issues.len(),
                    report.rerender_frames.len(),
                    report.rerender_summary()
                ));
            }
            Ok(format!(
                "Verified '{}' ({} frames, {} issues)",
                report.sequence_label,
                report.files_scanned,
                report.issues.len()
            ))
        }
        FlowStepKind::TranscodeMedia {
            preset_name,
            input_override,
            output_dir_override,
        } => {
            let preset = config
                .presets
                .transcoder
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(preset_name))
                .or_else(|| config.presets.transcoder.first())
                .ok_or_else(|| "No transcoder preset found".to_string())?;

            let input_path = if !input_override.trim().is_empty() {
                PathBuf::from(input_override.trim())
            } else if let Some(f) = &ctx.active_folder {
                f.clone()
            } else {
                return Err("No input folder/file specified or chained for TranscodeMedia".into());
            };

            let out_dir = if !output_dir_override.trim().is_empty() {
                Some(PathBuf::from(output_dir_override.trim()))
            } else {
                config.last_transcode_output_dir.clone()
            };

            let input = if input_path.is_dir() {
                let seqs = detect_image_sequences(&input_path).map_err(|e| e.to_string())?;
                let first = seqs
                    .into_iter()
                    .next()
                    .ok_or_else(|| format!("No image sequence found in {}", input_path.display()))?;
                TranscodeInput::ImageSequence(first)
            } else {
                TranscodeInput::VideoFile(input_path.clone())
            };

            let ext = preset.video_preset.extension();
            let output_path = compute_output_path(&input, out_dir.as_deref(), ext);
            let job = TranscodeJob {
                id: 1,
                input,
                output_path: output_path.clone(),
                video_preset: preset.video_preset,
                crf: preset.crf.parse::<u8>().unwrap_or(18),
                audio: preset.audio,
                scale: preset.scale,
                fps: preset.fps,
                exr_srgb_gamma: preset.exr_srgb_gamma,
                extra_ffmpeg_args: preset.extra_ffmpeg_args.clone(),
                image_format: preset.image_format,
                jpeg_quality: preset.jpeg_quality.parse::<u8>().unwrap_or(90),
                overwrite: preset.overwrite,
                review: preset.review.clone(),
                status: TranscodeJobStatus::Pending,
                elapsed_secs: None,
            };

            let ffmpeg = config
                .ffmpeg_path
                .clone()
                .or_else(detect_ffmpeg_executable)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "ffmpeg".into());

            let (ttx, trx) = mpsc::channel();
            run_transcode_batch(vec![job], ffmpeg, cancel.clone(), ttx);

            let mut ok = false;
            let mut err_msg = String::new();
            for ev in trx {
                match ev {
                    TranscodeEvent::Log { line, .. } => {
                        let _ = tx.send(FlowEvent::Log(format!("  {line}")));
                    }
                    TranscodeEvent::JobFinished { status, .. } => match status {
                        TranscodeJobStatus::Completed => ok = true,
                        TranscodeJobStatus::Failed(e) => err_msg = e,
                        TranscodeJobStatus::Cancelled => err_msg = "Transcode cancelled".into(),
                        _ => {}
                    },
                    _ => {}
                }
            }
            if !ok {
                return Err(if err_msg.is_empty() {
                    "Transcode failed".into()
                } else {
                    err_msg
                });
            }
            ctx.last_video_path = Some(output_path.clone());
            if let Some(parent) = output_path.parent() {
                ctx.active_folder = Some(parent.to_path_buf());
            }
            Ok(format!("Transcoded to {}", output_path.display()))
        }
        FlowStepKind::RenameSequence {
            preset_name,
            folder_override,
        } => {
            let dir = if !folder_override.trim().is_empty() {
                PathBuf::from(folder_override.trim())
            } else {
                ctx.active_folder
                    .clone()
                    .ok_or_else(|| "No folder specified or chained for RenameSequence".to_string())?
            };
            let preset = config
                .presets
                .renamer
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(preset_name))
                .ok_or_else(|| format!("Renamer preset '{preset_name}' not found"))?;

            let mode = if preset.use_existing {
                RenameMode::PrefixSuffix {
                    prefix: preset.prefix.clone(),
                    suffix: preset.suffix.clone(),
                    find: preset.find.clone(),
                    replace: preset.replace.clone(),
                    use_regex: preset.use_regex,
                }
            } else {
                RenameMode::Sequential {
                    new_name: preset.new_name.clone(),
                    start_num: preset.start_num.parse().unwrap_or(1),
                    step: preset.step.parse().unwrap_or(1),
                    padding: preset.padding.parse().unwrap_or(4),
                    separator: preset.separator,
                }
            };
            let rcfg = RenameConfig {
                source_dir: dir.clone(),
                copy_to_dest: false,
                dest_dir: None,
                mode,
                extension_filter: preset.extension_filter.clone(),
                include_hidden: preset.include_hidden,
                sort_order: preset.sort_order,
            };
            let plan = plan_rename(&rcfg).map_err(|e| e.to_string())?;
            let batch = execute_rename(&rcfg, &plan).map_err(|e| e.to_string())?;
            ctx.active_folder = Some(dir);
            Ok(format!("Renamed {} file(s)", batch.ops.len()))
        }
        FlowStepKind::SyncFolder {
            preset_name,
            source_override,
            target_dir,
            extra_targets,
        } => {
            let src = if !source_override.trim().is_empty() {
                PathBuf::from(source_override.trim())
            } else {
                ctx.active_folder
                    .clone()
                    .or_else(|| ctx.project_root.clone())
                    .ok_or_else(|| "No source folder specified or chained for SyncFolder".to_string())?
            };
            if target_dir.trim().is_empty() {
                return Err("Set Target Directory on the SyncFolder step first.".into());
            }
            let preset = config
                .presets
                .sync
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(preset_name));

            let mut opts = SyncOptions {
                source: src,
                target: PathBuf::from(target_dir.trim()),
                extra_targets: extra_targets
                    .iter()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| PathBuf::from(s.trim()))
                    .collect(),
                ..Default::default()
            };
            if let Some(p) = preset {
                opts.backend = p.backend();
                opts.delete_extraneous = p.delete_extraneous;
                opts.dry_run = p.dry_run;
                opts.preserve_timestamps = p.preserve_timestamps;
                opts.mac_extended_attrs = p.mac_extended_attrs;
                opts.verify_checksums = p.verify_checksums;
                opts.resume_partial = p.resume_partial;
                opts.recoverable_delete = p.recoverable_delete;
                opts.exclude_patterns = p
                    .exclude_patterns
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                opts.extra_rsync_args = p.extra_rsync_args.clone();
            }

            let (stx, srx) = mpsc::channel();
            run_sync(opts, cancel.clone(), stx);

            let mut ok = false;
            let mut summary_msg = String::new();
            let mut err_msg = String::new();
            for ev in srx {
                match ev {
                    SyncEvent::Log(l) => {
                        let _ = tx.send(FlowEvent::Log(format!("  {l}")));
                    }
                    SyncEvent::Finished(s) => {
                        ok = true;
                        summary_msg = format!(
                            "Synced ({} copied, {} updated, {} XXH3 verified)",
                            s.copied, s.updated, s.verified_count
                        );
                    }
                    SyncEvent::Error(e) => err_msg = e,
                    SyncEvent::Cancelled => err_msg = "Sync cancelled".into(),
                    _ => {}
                }
            }
            if !ok {
                return Err(if err_msg.is_empty() {
                    "Sync failed".into()
                } else {
                    err_msg
                });
            }
            Ok(summary_msg)
        }
        FlowStepKind::ValidateDelivery {
            spec_name,
            file_override,
        } => {
            let file = if !file_override.trim().is_empty() {
                PathBuf::from(file_override.trim())
            } else {
                ctx.last_video_path
                    .clone()
                    .ok_or_else(|| "No video file specified or chained for ValidateDelivery".to_string())?
            };
            let specs = default_delivery_specs();
            let spec = specs
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(spec_name))
                .unwrap_or(&specs[0]);
            let rep = validate_delivery_spec(&file, spec, config.ffmpeg_path.as_deref());
            if !rep.passed() {
                let failed: Vec<String> = rep
                    .checks
                    .iter()
                    .filter(|c| !c.passed)
                    .map(|c| format!("{}: {} (exp {})", c.rule, c.actual, c.expected))
                    .collect();
                return Err(format!("Delivery spec failed: {}", failed.join("; ")));
            }
            Ok(format!("Delivery spec '{}' passed", spec.name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn executes_chained_project_and_sync_flow_workflow() {
        let work = tempdir().unwrap();
        let mirror = tempdir().unwrap();

        let wf = FlowWorkflow {
            name: "Create + Sync Test".into(),
            description: "Creates project, generates texture, mirrors to backup".into(),
            steps: vec![
                FlowStep {
                    id: 1,
                    label: "Create Project".into(),
                    enabled: true,
                    kind: FlowStepKind::CreateProject {
                        template_name: "3D Project".into(),
                        project_name: "FlowDemo".into(),
                        parent_dir: work.path().display().to_string(),
                        configure_blend: false,
                        generate_default_texture: true,
                    },
                },
                FlowStep {
                    id: 2,
                    label: "Sync Project to Backup".into(),
                    enabled: true,
                    kind: FlowStepKind::SyncFolder {
                        preset_name: "Safe Backup (XXH3 Verified)".into(),
                        source_override: work.path().join("FlowDemo").display().to_string(),
                        target_dir: mirror.path().display().to_string(),
                        extra_targets: Vec::new(),
                    },
                },
            ],
        };

        let (tx, rx) = mpsc::channel();
        run_flow_workflow(wf, AppConfig::default(), Arc::new(AtomicBool::new(false)), tx);

        let events: Vec<_> = rx.iter().collect();
        let finished = events.iter().find_map(|e| match e {
            FlowEvent::FlowFinished { succeeded, .. } => Some(*succeeded),
            _ => None,
        });
        assert_eq!(finished, Some(true));
        assert!(work.path().join("FlowDemo/Textures").is_dir());
        assert!(mirror.path().join("Textures").is_dir());
    }
}
