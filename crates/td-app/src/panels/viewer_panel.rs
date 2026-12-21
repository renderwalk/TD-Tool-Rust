use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::{Frame, RgbaImage};

use td_core::color_engine::{ChannelView, ColorViewTransform, CubeLut, GradeSettings};
use td_core::config::{AppConfig, save_config};
use td_core::presets::ViewerPreset;
use td_core::scopes::{PixelSample, ScopeImage, compute_viewer_scopes, sample_pixel};
use td_core::viewer::{
    CompareMode, DecodedFrame, FPS_PRESETS, MediaInfo, MediaKind, PreviewScale, StreamEvent,
    composite_ab_bgra, decode_single_frame_with_layer, format_timecode, open_media,
    resolve_ffmpeg_path, send_stream_event, stream_video_frames,
};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, panel_header, section_card, section_title,
    status_badge,
};

const MAX_RAM_CACHED_FRAMES: usize = 240;
const ZOOM_LEVELS: &[u16] = &[200, 150, 100, 75, 50, 25];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewerZoom {
    Fit,
    Percent(u16),
}

struct ScopeRenderImages {
    histogram: Arc<RenderImage>,
    waveform: Arc<RenderImage>,
    vectorscope: Arc<RenderImage>,
}

fn scope_to_render_image(scope: ScopeImage) -> Option<Arc<RenderImage>> {
    let rgba = RgbaImage::from_raw(scope.width, scope.height, scope.bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(rgba)])))
}

pub struct ViewerPanel {
    config: Arc<Mutex<AppConfig>>,
    focus_handle: FocusHandle,
    presets: Vec<ViewerPreset>,
    selected_preset: Option<String>,
    preset_name_input: Entity<InputState>,

    // Primary A media & optional B comparison media
    media: Option<MediaInfo>,
    media_b: Option<MediaInfo>,
    selected_exr_layer: Option<String>,
    compare_mode: CompareMode,
    wipe_x: f32,
    is_dragging_wipe: bool,
    diff_gain: f32,

    // Color management, exposure, gamma, channel isolation & .cube LUT
    grade: GradeSettings,
    loaded_lut: Option<Arc<CubeLut>>,

    // Playback & transport state
    current_frame: usize,
    pub is_playing: bool,
    loop_playback: bool,
    preview_scale: PreviewScale,
    zoom: ViewerZoom,
    playback_fps: f64,
    fps_input: Entity<InputState>,

    // RAM-cached raw frames (A & B) + graded GPU RenderImage cache
    raw_cache_a: HashMap<usize, Arc<DecodedFrame>>,
    raw_order_a: VecDeque<usize>,
    raw_cache_b: HashMap<usize, Arc<DecodedFrame>>,
    raw_order_b: VecDeque<usize>,
    frame_cache: HashMap<usize, Arc<RenderImage>>,
    cache_order: VecDeque<usize>,
    pending_drops: Vec<Arc<RenderImage>>,

    // Active displayed frame state (for Pixel Inspector & Scopes)
    current_image: Option<Arc<RenderImage>>,
    current_display_dims: (u32, u32),
    current_display_bgra: Option<Vec<u8>>,
    current_raw_a: Option<Arc<DecodedFrame>>,
    is_loading_frame: bool,

    // Live Scopes & Pixel Inspector
    show_scopes: bool,
    scopes_images: Option<ScopeRenderImages>,
    hovered_pixel: Option<PixelSample>,

    // Background RAM pre-cache worker
    is_precaching: bool,
    precache_cancel: Option<Arc<AtomicBool>>,

    // Playback & decode cancellation generations
    playback_cancel: Option<Arc<AtomicBool>>,
    seek_generation: u64,

    // Interactive timeline scrubbing & viewport zoom/pan
    scrub_bounds: Rc<Cell<Bounds<Pixels>>>,
    is_scrubbing: bool,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    pan_offset: Point<Pixels>,
    pan_drag_start: Option<(Point<Pixels>, Point<Pixels>)>,

    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl ViewerPanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let presets = config.lock().unwrap().presets.viewer.clone();
        let preset_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Viewer preset name..."));
        let fps_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("24")
                .default_value("24")
        });

        let sub1 = cx.subscribe_in(
            &fps_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.apply_fps_input(cx);
                }
            },
        );
        let sub2 = cx.subscribe_in(
            &preset_name_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.save_preset(window, cx);
                }
            },
        );

        Self {
            config,
            focus_handle,
            presets,
            selected_preset: None,
            preset_name_input,
            media: None,
            media_b: None,
            selected_exr_layer: None,
            compare_mode: CompareMode::Off,
            wipe_x: 0.5,
            is_dragging_wipe: false,
            diff_gain: 4.0,
            grade: GradeSettings::default(),
            loaded_lut: None,
            current_frame: 0,
            is_playing: false,
            loop_playback: true,
            preview_scale: PreviewScale::Fit1080p,
            zoom: ViewerZoom::Fit,
            playback_fps: 24.0,
            fps_input,
            raw_cache_a: HashMap::new(),
            raw_order_a: VecDeque::new(),
            raw_cache_b: HashMap::new(),
            raw_order_b: VecDeque::new(),
            frame_cache: HashMap::new(),
            cache_order: VecDeque::new(),
            pending_drops: Vec::new(),
            current_image: None,
            current_display_dims: (0, 0),
            current_display_bgra: None,
            current_raw_a: None,
            is_loading_frame: false,
            show_scopes: false,
            scopes_images: None,
            hovered_pixel: None,
            is_precaching: false,
            precache_cancel: None,
            playback_cancel: None,
            seek_generation: 0,
            scrub_bounds: Rc::new(Cell::new(Bounds::default())),
            is_scrubbing: false,
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            pan_offset: Point::default(),
            pan_drag_start: None,
            feedback: None,
            _subscriptions: vec![sub1, sub2],
        }
    }

    fn persist_presets(&self) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.presets.viewer = self.presets.clone();
            let _ = save_config(&cfg);
        }
    }

    fn apply_preset(&mut self, p: &ViewerPreset, window: &mut Window, cx: &mut Context<Self>) {
        self.loop_playback = p.loop_playback;
        self.grade.exposure_ev = p.exposure_ev;
        self.grade.gamma = p.gamma;
        self.grade.transform = p.color_transform;
        self.set_fps(p.fps, window, cx);
        self.set_preview_scale(p.preview_scale, cx);
        self.invalidate_graded_cache();
        self.refresh_current_display();
        self.selected_preset = Some(p.name.clone());
        self.feedback = Some((format!("Applied viewer preset '{}'.", p.name), false));
        cx.notify();
    }

    fn save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.preset_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.feedback = Some(("Enter a preset name first.".into(), true));
            cx.notify();
            return;
        }
        let preset = ViewerPreset {
            name: name.clone(),
            fps: self.playback_fps,
            loop_playback: self.loop_playback,
            preview_scale: self.preview_scale,
            exposure_ev: self.grade.exposure_ev,
            gamma: self.grade.gamma,
            color_transform: self.grade.transform,
        };
        if let Some(ex) = self
            .presets
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(&name))
        {
            *ex = preset;
        } else {
            self.presets.push(preset);
        }
        self.selected_preset = Some(name.clone());
        self.preset_name_input
            .update(cx, |st, cx| st.set_value("", window, cx));
        self.persist_presets();
        self.feedback = Some((format!("Saved viewer preset '{name}'."), false));
        cx.notify();
    }

    fn delete_selected_preset(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.selected_preset.take() else {
            return;
        };
        self.presets.retain(|p| p.name != name);
        self.persist_presets();
        self.feedback = Some((format!("Deleted viewer preset '{name}'."), false));
        cx.notify();
    }

    fn ffmpeg_hint(&self) -> Option<PathBuf> {
        self.config
            .lock()
            .ok()
            .and_then(|cfg| cfg.ffmpeg_path.clone())
    }

    fn stop_playback(&mut self) {
        self.is_playing = false;
        if let Some(flag) = self.playback_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn stop_precaching(&mut self) {
        self.is_precaching = false;
        if let Some(flag) = self.precache_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    fn invalidate_graded_cache(&mut self) {
        for (_, img) in self.frame_cache.drain() {
            self.pending_drops.push(img);
        }
        self.cache_order.clear();
    }

    fn clear_scopes_images(&mut self) {
        if let Some(sc) = self.scopes_images.take() {
            self.pending_drops.push(sc.histogram);
            self.pending_drops.push(sc.waveform);
            self.pending_drops.push(sc.vectorscope);
        }
    }

    fn clear_cache(&mut self) {
        self.stop_precaching();
        self.invalidate_graded_cache();
        self.raw_cache_a.clear();
        self.raw_order_a.clear();
        if let Some(cur) = self.current_image.take() {
            self.pending_drops.push(cur);
        }
        self.current_display_bgra = None;
        self.current_raw_a = None;
        self.current_display_dims = (0, 0);
        self.hovered_pixel = None;
        self.clear_scopes_images();
    }

    fn clear_cache_b(&mut self) {
        self.raw_cache_b.clear();
        self.raw_order_b.clear();
    }

    fn store_raw_a(&mut self, frame: Arc<DecodedFrame>) {
        let idx = frame.index;
        if self.raw_cache_a.insert(idx, frame).is_none() {
            self.raw_order_a.push_back(idx);
            while self.raw_cache_a.len() > MAX_RAM_CACHED_FRAMES {
                let cur = self.current_frame;
                let victim_pos = self
                    .raw_order_a
                    .iter()
                    .position(|&k| k != cur && k != idx && k < cur)
                    .or_else(|| {
                        self.raw_order_a
                            .iter()
                            .enumerate()
                            .filter(|&(_, &k)| k != cur && k != idx)
                            .max_by_key(|&(_, &k)| k.abs_diff(cur))
                            .map(|(pos, _)| pos)
                    });
                let Some(pos) = victim_pos else {
                    break;
                };
                if let Some(evict_idx) = self.raw_order_a.remove(pos) {
                    self.raw_cache_a.remove(&evict_idx);
                }
            }
        }
    }

    fn store_raw_b(&mut self, frame: Arc<DecodedFrame>) {
        let idx = frame.index;
        if self.raw_cache_b.insert(idx, frame).is_none() {
            self.raw_order_b.push_back(idx);
            while self.raw_cache_b.len() > 96 {
                if let Some(evict_idx) = self.raw_order_b.pop_front() {
                    self.raw_cache_b.remove(&evict_idx);
                }
            }
        }
    }

    fn store_gpu_image(&mut self, idx: usize, render_img: Arc<RenderImage>) {
        if let Some(prev) = self.frame_cache.insert(idx, render_img) {
            self.pending_drops.push(prev);
        } else {
            self.cache_order.push_back(idx);
            while self.frame_cache.len() > MAX_RAM_CACHED_FRAMES {
                let cur = self.current_frame;
                let victim_pos = self
                    .cache_order
                    .iter()
                    .position(|&k| k != cur && k != idx && k < cur)
                    .or_else(|| {
                        self.cache_order
                            .iter()
                            .enumerate()
                            .filter(|&(_, &k)| k != cur && k != idx)
                            .max_by_key(|&(_, &k)| k.abs_diff(cur))
                            .map(|(pos, _)| pos)
                    });
                let Some(pos) = victim_pos else {
                    break;
                };
                if let Some(evict_idx) = self.cache_order.remove(pos)
                    && let Some(evicted) = self.frame_cache.remove(&evict_idx)
                {
                    self.pending_drops.push(evicted);
                }
            }
        }
    }

    fn build_graded_composite(
        &self,
        raw_a: &DecodedFrame,
        raw_b: Option<&DecodedFrame>,
    ) -> (u32, u32, Vec<u8>) {
        let lut = self.loaded_lut.as_deref();
        let a_bgra = raw_a.render_graded_bgra(&self.grade, lut);
        if self.compare_mode != CompareMode::Off
            && let Some(rb) = raw_b
        {
            let b_bgra = rb.render_graded_bgra(&self.grade, lut);
            composite_ab_bgra(
                &a_bgra,
                raw_a.width,
                raw_a.height,
                &b_bgra,
                rb.width,
                rb.height,
                self.compare_mode,
                self.wipe_x,
                self.diff_gain,
            )
        } else {
            (raw_a.width, raw_a.height, a_bgra)
        }
    }

    fn update_scopes_from_current(&mut self) {
        if !self.show_scopes {
            return;
        }
        let Some(bgra) = &self.current_display_bgra else {
            return;
        };
        let (w, h) = self.current_display_dims;
        if w == 0 || h == 0 {
            return;
        }
        let scopes = compute_viewer_scopes(bgra, w, h);
        self.clear_scopes_images();
        if let (Some(h_img), Some(w_img), Some(v_img)) = (
            scope_to_render_image(scopes.histogram),
            scope_to_render_image(scopes.waveform),
            scope_to_render_image(scopes.vectorscope),
        ) {
            self.scopes_images = Some(ScopeRenderImages {
                histogram: h_img,
                waveform: w_img,
                vectorscope: v_img,
            });
        }
    }

    /// Re-grade & re-composite the active frame from RAM immediately (zero disk I/O!).
    fn refresh_current_display(&mut self) {
        let cur = self.current_frame;
        let Some(raw_a) = self.raw_cache_a.get(&cur).cloned() else {
            return;
        };
        let b_idx = self
            .media_b
            .as_ref()
            .map(|mb| cur.min(mb.frame_count.saturating_sub(1)));
        let raw_b = b_idx.and_then(|i| self.raw_cache_b.get(&i).cloned());

        let (dw, dh, bgra) = self.build_graded_composite(&raw_a, raw_b.as_deref());
        let Some(rgba) = RgbaImage::from_raw(dw, dh, bgra.clone()) else {
            return;
        };
        let render_img = Arc::new(RenderImage::new(vec![Frame::new(rgba)]));
        self.store_gpu_image(cur, render_img.clone());
        self.current_image = Some(render_img);
        self.current_display_dims = (dw, dh);
        self.current_display_bgra = Some(bgra);
        self.current_raw_a = Some(raw_a);
        self.update_scopes_from_current();
    }

    fn cache_decoded_frame(&mut self, decoded: DecodedFrame) -> Option<Arc<RenderImage>> {
        let idx = decoded.index;
        let arc_raw = Arc::new(decoded);
        self.store_raw_a(arc_raw.clone());

        let b_idx = self
            .media_b
            .as_ref()
            .map(|mb| idx.min(mb.frame_count.saturating_sub(1)));
        let raw_b = b_idx.and_then(|i| self.raw_cache_b.get(&i).cloned());

        let (dw, dh, bgra) = self.build_graded_composite(&arc_raw, raw_b.as_deref());
        let rgba = RgbaImage::from_raw(dw, dh, bgra.clone())?;
        let render_img = Arc::new(RenderImage::new(vec![Frame::new(rgba)]));
        self.store_gpu_image(idx, render_img.clone());

        if idx == self.current_frame {
            self.current_display_dims = (dw, dh);
            self.current_display_bgra = Some(bgra);
            self.current_raw_a = Some(arc_raw);
            self.update_scopes_from_current();
        }
        Some(render_img)
    }

    fn frames_buffered_ahead(&self) -> usize {
        let mut count = 0usize;
        let mut idx = self.current_frame + 1;
        while count < 24 && self.frame_cache.contains_key(&idx) {
            count += 1;
            idx += 1;
        }
        count
    }

    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_playback();
        self.clear_cache();
        self.current_frame = 0;
        self.pan_offset = Point::default();
        self.pan_drag_start = None;
        self.selected_exr_layer = None;
        self.feedback = None;

        let default_fps = self.playback_fps;
        let ffmpeg_hint = self.ffmpeg_hint();
        let window_handle = window.window_handle();

        self.is_loading_frame = true;
        cx.notify();

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let res = open_media(&path, default_fps, ffmpeg_hint.as_deref());
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(res) => {
                        let _ = cx.update_window(window_handle, |_, window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.is_loading_frame = false;
                                match res {
                                    Ok(info) => {
                                        this.playback_fps = info.fps;
                                        let fps_text = format_fps_display(info.fps);
                                        this.fps_input.update(cx, |st, cx| {
                                            st.set_value(fps_text, window, cx);
                                        });
                                        // Auto-select default EXR layer & ACES Filmic view transform for linear EXRs
                                        if info.is_exr {
                                            this.selected_exr_layer = info
                                                .exr_layers
                                                .first()
                                                .map(|l| l.name.clone());
                                            if this.grade.transform == ColorViewTransform::Bypass {
                                                this.grade.transform =
                                                    ColorViewTransform::AcesFilmic;
                                            }
                                        } else {
                                            this.selected_exr_layer = None;
                                        }
                                        this.media = Some(info);
                                        this.current_frame = 0;
                                        this.feedback = None;
                                        this.seek_to_frame(0, cx);
                                    }
                                    Err(e) => {
                                        this.media = None;
                                        this.feedback = Some((e.to_string(), true));
                                        cx.notify();
                                    }
                                }
                            });
                        });
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(20))
                            .await;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
        })
        .detach();
    }

    fn open_path_b(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.stop_playback();
        self.clear_cache_b();
        let default_fps = self.playback_fps;
        let ffmpeg_hint = self.ffmpeg_hint();

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let res = open_media(&path, default_fps, ffmpeg_hint.as_deref());
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(res) => {
                        let _ = this.update(cx, |this, cx| match res {
                            Ok(info) => {
                                let title = info.title.clone();
                                this.media_b = Some(info);
                                if this.compare_mode == CompareMode::Off {
                                    this.compare_mode = CompareMode::Wipe;
                                    this.wipe_x = 0.5;
                                }
                                this.invalidate_graded_cache();
                                this.feedback = Some((
                                    format!("Loaded B compare source '{title}' (drag canvas to wipe)."),
                                    false,
                                ));
                                let cur = this.current_frame;
                                this.seek_to_frame(cur, cx);
                            }
                            Err(e) => {
                                this.feedback = Some((format!("B load error: {e}"), true));
                                cx.notify();
                            }
                        });
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(20))
                            .await;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
        })
        .detach();
    }

    fn pick_video_or_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open Video File or Image Sequence Frame".into()),
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.open_path(path, window, cx);
                    });
                });
            }
        })
        .detach();
    }

    fn pick_b_source(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Open B Comparison Media (Video, Frame, or Sequence Folder)".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.open_path_b(path, cx);
                });
            }
        })
        .detach();
    }

    fn pick_sequence_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Image Sequence Folder".into()),
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.open_path(dir, window, cx);
                    });
                });
            }
        })
        .detach();
    }

    fn pick_cube_lut(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Load .cube 1D / 3D LUT File".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| match CubeLut::from_file(&path) {
                    Ok(lut) => {
                        let label = format!("{} ({})", lut.title, lut.size_label());
                        this.loaded_lut = Some(Arc::new(lut));
                        this.grade.lut_enabled = true;
                        this.invalidate_graded_cache();
                        this.refresh_current_display();
                        this.feedback = Some((format!("Loaded LUT: {label}"), false));
                        cx.notify();
                    }
                    Err(e) => {
                        this.feedback = Some((e.to_string(), true));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn set_exr_layer(&mut self, layer: String, cx: &mut Context<Self>) {
        if self.selected_exr_layer.as_deref() == Some(&layer) {
            return;
        }
        self.stop_playback();
        self.selected_exr_layer = Some(layer);
        self.clear_cache();
        let cur = self.current_frame;
        self.seek_to_frame(cur, cx);
    }

    fn set_color_transform(&mut self, transform: ColorViewTransform, cx: &mut Context<Self>) {
        if self.grade.transform == transform {
            return;
        }
        self.grade.transform = transform;
        self.invalidate_graded_cache();
        self.refresh_current_display();
        cx.notify();
    }

    fn adjust_exposure(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.grade.exposure_ev = (self.grade.exposure_ev + delta).clamp(-6.0, 6.0);
        // Snap near zero cleanly
        if self.grade.exposure_ev.abs() < 0.05 {
            self.grade.exposure_ev = 0.0;
        }
        self.invalidate_graded_cache();
        self.refresh_current_display();
        cx.notify();
    }

    fn reset_exposure(&mut self, cx: &mut Context<Self>) {
        self.grade.exposure_ev = 0.0;
        self.invalidate_graded_cache();
        self.refresh_current_display();
        cx.notify();
    }

    fn adjust_gamma(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.grade.gamma = ((self.grade.gamma + delta) * 10.0).round() / 10.0;
        self.grade.gamma = self.grade.gamma.clamp(0.2, 4.0);
        self.invalidate_graded_cache();
        self.refresh_current_display();
        cx.notify();
    }

    fn reset_gamma(&mut self, cx: &mut Context<Self>) {
        self.grade.gamma = 1.0;
        self.invalidate_graded_cache();
        self.refresh_current_display();
        cx.notify();
    }

    fn set_channel(&mut self, ch: ChannelView, cx: &mut Context<Self>) {
        if self.grade.channel == ch {
            return;
        }
        self.grade.channel = ch;
        self.invalidate_graded_cache();
        self.refresh_current_display();
        cx.notify();
    }

    fn set_compare_mode(&mut self, mode: CompareMode, cx: &mut Context<Self>) {
        if self.compare_mode == mode {
            return;
        }
        self.compare_mode = mode;
        self.invalidate_graded_cache();
        let cur = self.current_frame;
        if mode != CompareMode::Off && self.media_b.is_some() {
            let b_idx = self
                .media_b
                .as_ref()
                .map(|mb| cur.min(mb.frame_count.saturating_sub(1)))
                .unwrap_or(0);
            if !self.raw_cache_b.contains_key(&b_idx) {
                self.seek_to_frame(cur, cx);
                return;
            }
        }
        self.refresh_current_display();
        cx.notify();
    }

    fn toggle_scopes(&mut self, cx: &mut Context<Self>) {
        self.show_scopes = !self.show_scopes;
        if self.show_scopes {
            self.update_scopes_from_current();
        } else {
            self.clear_scopes_images();
        }
        cx.notify();
    }

    /// Background RAM Pre-Cache of up to `MAX_RAM_CACHED_FRAMES` for silky-smooth real-time playback.
    fn toggle_ram_precache(&mut self, cx: &mut Context<Self>) {
        if self.is_precaching {
            self.stop_precaching();
            cx.notify();
            return;
        }
        let Some(media) = self.media.clone() else {
            return;
        };
        if media.frame_count <= 1 {
            return;
        }

        self.is_precaching = true;
        let cancel = Arc::new(AtomicBool::new(false));
        self.precache_cancel = Some(cancel.clone());
        let scale = self.preview_scale;
        let layer = self.selected_exr_layer.clone();
        let ffmpeg_hint = self.ffmpeg_hint();
        let start_idx = self.current_frame;
        let target_count = media.frame_count.min(MAX_RAM_CACHED_FRAMES);
        let already_cached: std::collections::HashSet<usize> =
            self.raw_cache_a.keys().copied().collect();

        let (tx, rx) = mpsc::sync_channel::<DecodedFrame>(8);
        let cancel_worker = cancel.clone();

        std::thread::spawn(move || {
            let mut order = Vec::with_capacity(target_count);
            for offset in 0..target_count {
                let idx = (start_idx + offset) % media.frame_count;
                if !already_cached.contains(&idx) {
                    order.push(idx);
                }
            }
            for idx in order {
                if cancel_worker.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(frame) = decode_single_frame_with_layer(
                    &media,
                    idx,
                    scale,
                    layer.as_deref(),
                    ffmpeg_hint.as_deref(),
                ) && tx.send(frame).is_err()
                {
                    break;
                }
            }
        });

        cx.spawn(async move |this, cx| {
            loop {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let mut batch = Vec::new();
                let mut disconnected = false;
                for _ in 0..4 {
                    match rx.try_recv() {
                        Ok(f) => batch.push(f),
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if !batch.is_empty() || disconnected {
                    let res = this.update(cx, |this, cx| {
                        for frame in batch {
                            let _ = this.cache_decoded_frame(frame);
                        }
                        if disconnected {
                            this.is_precaching = false;
                            this.precache_cancel = None;
                            this.feedback = Some((
                                format!(
                                    "RAM pre-cache complete ({} frames ready for real-time playback).",
                                    this.raw_cache_a.len()
                                ),
                                false,
                            ));
                        }
                        cx.notify();
                    });
                    if res.is_err() || disconnected {
                        break;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            }
        })
        .detach();

        cx.notify();
    }

    fn seek_to_frame(&mut self, target: usize, cx: &mut Context<Self>) {
        let Some(media) = self.media.clone() else {
            return;
        };
        let clamped = target.min(media.frame_count.saturating_sub(1));
        self.current_frame = clamped;

        let need_b = self.compare_mode != CompareMode::Off && self.media_b.is_some();
        let b_idx = self
            .media_b
            .as_ref()
            .map(|mb| clamped.min(mb.frame_count.saturating_sub(1)));
        let have_b = !need_b
            || b_idx.is_some_and(|i| self.raw_cache_b.contains_key(&i));

        if self.raw_cache_a.contains_key(&clamped) && have_b {
            self.refresh_current_display();
            self.is_loading_frame = false;
            cx.notify();
            return;
        }

        self.seek_generation = self.seek_generation.wrapping_add(1);
        let generation = self.seek_generation;
        let scale = self.preview_scale;
        let layer = self.selected_exr_layer.clone();
        let ffmpeg_hint = self.ffmpeg_hint();
        let media_b = if need_b && !have_b {
            self.media_b.clone()
        } else {
            None
        };
        let have_a = self.raw_cache_a.contains_key(&clamped);
        self.is_loading_frame = true;
        cx.notify();

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let res_a = if have_a {
                Ok(None)
            } else {
                decode_single_frame_with_layer(
                    &media,
                    clamped,
                    scale,
                    layer.as_deref(),
                    ffmpeg_hint.as_deref(),
                )
                .map(Some)
            };
            let res_b = media_b.and_then(|mb| {
                let bi = clamped.min(mb.frame_count.saturating_sub(1));
                decode_single_frame_with_layer(&mb, bi, scale, None, ffmpeg_hint.as_deref()).ok()
            });
            let _ = tx.send((res_a, res_b));
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok((res_a, res_b)) => {
                        let _ = this.update(cx, |this, cx| {
                            if this.seek_generation != generation {
                                return;
                            }
                            this.is_loading_frame = false;
                            if let Some(fb) = res_b {
                                this.store_raw_b(Arc::new(fb));
                            }
                            match res_a {
                                Ok(Some(decoded)) => {
                                    this.store_raw_a(Arc::new(decoded));
                                    this.refresh_current_display();
                                    this.feedback = None;
                                }
                                Ok(None) => {
                                    this.refresh_current_display();
                                    this.feedback = None;
                                }
                                Err(e) => {
                                    this.feedback = Some((e.to_string(), true));
                                }
                            }
                            cx.notify();
                        });
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(12))
                            .await;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
        })
        .detach();
    }

    fn rewind_to_start(&mut self, cx: &mut Context<Self>) {
        self.stop_playback();
        self.seek_to_frame(0, cx);
    }

    fn fast_forward_to_end(&mut self, cx: &mut Context<Self>) {
        self.stop_playback();
        if let Some(media) = &self.media {
            let last = media.frame_count.saturating_sub(1);
            self.seek_to_frame(last, cx);
        }
    }

    fn step_backward(&mut self, cx: &mut Context<Self>) {
        self.stop_playback();
        let Some(media) = &self.media else {
            return;
        };
        if media.frame_count == 0 {
            return;
        }
        let target = if self.current_frame > 0 {
            self.current_frame - 1
        } else if self.loop_playback {
            media.frame_count - 1
        } else {
            0
        };
        self.seek_to_frame(target, cx);
    }

    fn step_forward(&mut self, cx: &mut Context<Self>) {
        self.stop_playback();
        let Some(media) = &self.media else {
            return;
        };
        if media.frame_count == 0 {
            return;
        }
        let last = media.frame_count - 1;
        let target = if self.current_frame < last {
            self.current_frame + 1
        } else if self.loop_playback {
            0
        } else {
            last
        };
        self.seek_to_frame(target, cx);
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.is_playing {
            self.stop_playback();
            // Refresh pixel inspector / scopes cleanly on pause
            self.refresh_current_display();
            cx.notify();
            return;
        }
        let Some(media) = self.media.clone() else {
            return;
        };
        if media.frame_count <= 1 {
            return;
        }

        if self.current_frame >= media.frame_count - 1 {
            self.current_frame = 0;
        }

        self.is_playing = true;
        self.feedback = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.playback_cancel = Some(cancel.clone());

        let start_frame = self.current_frame;
        let scale = self.preview_scale;
        let layer = self.selected_exr_layer.clone();
        let ffmpeg_hint = self.ffmpeg_hint();
        let (tx, rx) = mpsc::sync_channel::<StreamEvent>(12);

        let producer_media = media.clone();
        let producer_cancel = cancel.clone();
        let producer_loop = self.loop_playback;
        let cached_indices: std::collections::HashSet<usize> =
            self.raw_cache_a.keys().copied().collect();

        std::thread::spawn(move || match &producer_media.kind {
            MediaKind::Video { .. } => {
                let mut from = start_frame;
                loop {
                    if producer_cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    stream_video_frames(
                        producer_media.clone(),
                        from,
                        scale,
                        ffmpeg_hint.clone(),
                        producer_cancel.clone(),
                        tx.clone(),
                    );
                    if !producer_loop || producer_cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    from = 0;
                }
            }
            MediaKind::ImageSequence { .. } => {
                let mut idx = start_frame;
                while !producer_cancel.load(Ordering::Relaxed) {
                    if idx >= producer_media.frame_count {
                        let _ = send_stream_event(
                            &tx,
                            StreamEvent::Eof {
                                total_frames: producer_media.frame_count,
                            },
                            &producer_cancel,
                        );
                        if producer_loop {
                            idx = 0;
                        } else {
                            break;
                        }
                    }
                    if cached_indices.contains(&idx) {
                        idx += 1;
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    match decode_single_frame_with_layer(
                        &producer_media,
                        idx,
                        scale,
                        layer.as_deref(),
                        None,
                    ) {
                        Ok(frame) => {
                            if !send_stream_event(
                                &tx,
                                StreamEvent::Frame(frame),
                                &producer_cancel,
                            ) {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = send_stream_event(
                                &tx,
                                StreamEvent::Error(e.to_string()),
                                &producer_cancel,
                            );
                            break;
                        }
                    }
                    idx += 1;
                }
            }
        });

        let playback_cancel = cancel;

        cx.spawn(async move |this, cx| {
            let mut next_tick = Instant::now();
            let mut producer_done = false;

            loop {
                if playback_cancel.load(Ordering::Relaxed) {
                    break;
                }

                let now = Instant::now();
                let should_advance = now >= next_tick;

                let step_result = this.update(cx, |this, cx| -> Option<(f64, bool)> {
                    if !this.is_playing || playback_cancel.load(Ordering::Relaxed) {
                        return None;
                    }

                    let mut budget = 16usize.saturating_sub(this.frames_buffered_ahead());
                    if !this.frame_cache.contains_key(&this.current_frame) {
                        budget = budget.max(4);
                    }
                    while budget > 0 {
                        match rx.try_recv() {
                            Ok(StreamEvent::Frame(decoded)) => {
                                let idx = decoded.index;
                                if let Some(media) = &mut this.media
                                    && idx >= media.frame_count
                                {
                                    media.frame_count = idx + 1;
                                }
                                if let Some(img) = this.cache_decoded_frame(decoded)
                                    && idx == this.current_frame
                                {
                                    this.current_image = Some(img);
                                }
                                budget -= 1;
                            }
                            Ok(StreamEvent::Eof { total_frames }) => {
                                if let Some(media) = &mut this.media
                                    && total_frames > 0
                                {
                                    media.frame_count = total_frames;
                                }
                            }
                            Ok(StreamEvent::Error(err)) => {
                                this.feedback = Some((err, true));
                                this.stop_playback();
                                cx.notify();
                                return None;
                            }
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                producer_done = true;
                                break;
                            }
                        }
                    }

                    let total_frames = this
                        .media
                        .as_ref()
                        .map(|m| m.frame_count)
                        .unwrap_or(0);

                    let mut advanced = false;
                    if should_advance && total_frames > 0 {
                        let next_idx = if this.current_frame + 1 < total_frames {
                            Some(this.current_frame + 1)
                        } else if this.loop_playback {
                            Some(0)
                        } else {
                            None
                        };

                        match next_idx {
                            Some(n) => {
                                // Use GPU cache if ready, else grade on-the-fly from RAM cache
                                if let Some(img) = this.frame_cache.get(&n).cloned() {
                                    this.current_frame = n;
                                    this.current_image = Some(img);
                                    if this.show_scopes && n.is_multiple_of(3) {
                                        this.refresh_current_display();
                                    }
                                    advanced = true;
                                } else if this.raw_cache_a.contains_key(&n) {
                                    this.current_frame = n;
                                    this.refresh_current_display();
                                    advanced = true;
                                } else if producer_done {
                                    if let Some(media) = &mut this.media {
                                        media.frame_count = this.current_frame + 1;
                                    }
                                    if this.loop_playback {
                                        this.current_frame = 0;
                                        if let Some(img) = this.frame_cache.get(&0).cloned() {
                                            this.current_image = Some(img);
                                            advanced = true;
                                        } else if this.raw_cache_a.contains_key(&0) {
                                            this.refresh_current_display();
                                            advanced = true;
                                        }
                                    } else {
                                        this.stop_playback();
                                    }
                                }
                            }
                            None => {
                                this.stop_playback();
                            }
                        }
                        cx.notify();
                    }
                    Some((this.playback_fps, advanced))
                });

                match step_result {
                    Ok(Some((fps, advanced))) => {
                        let frame_dur =
                            Duration::from_secs_f64((1.0 / fps.clamp(1.0, 240.0)).max(0.004));
                        if advanced {
                            next_tick += frame_dur;
                            if next_tick < Instant::now() {
                                next_tick = Instant::now() + frame_dur;
                            }
                        }
                        let wait = next_tick
                            .saturating_duration_since(Instant::now())
                            .min(Duration::from_millis(16));
                        cx.background_executor()
                            .timer(wait.max(Duration::from_millis(4)))
                            .await;
                    }
                    _ => break,
                }
            }
        })
        .detach();

        cx.notify();
    }

    fn set_fps(&mut self, fps: f64, window: &mut Window, cx: &mut Context<Self>) {
        let clamped = fps.clamp(1.0, 240.0);
        self.playback_fps = clamped;
        if let Some(media) = &mut self.media {
            media.fps = clamped;
        }
        let text = format_fps_display(clamped);
        self.fps_input
            .update(cx, |st, cx| st.set_value(text, window, cx));
        cx.notify();
    }

    fn apply_fps_input(&mut self, cx: &mut Context<Self>) {
        let raw = self.fps_input.read(cx).value().trim().to_string();
        if let Ok(parsed) = raw.parse::<f64>()
            && (1.0..=240.0).contains(&parsed)
        {
            self.playback_fps = parsed;
            if let Some(media) = &mut self.media {
                media.fps = parsed;
            }
            self.feedback = None;
        } else {
            self.feedback = Some(("Enter a valid framerate between 1 and 240 fps.".into(), true));
        }
        cx.notify();
    }

    fn set_preview_scale(&mut self, scale: PreviewScale, cx: &mut Context<Self>) {
        if self.preview_scale == scale {
            return;
        }
        let was_playing = self.is_playing;
        self.stop_playback();
        self.preview_scale = scale;
        self.clear_cache();
        self.clear_cache_b();
        let cur = self.current_frame;
        self.seek_to_frame(cur, cx);
        if was_playing {
            self.toggle_play(cx);
        }
    }

    fn set_zoom(&mut self, zoom: ViewerZoom, cx: &mut Context<Self>) {
        self.zoom = zoom;
        self.pan_offset = Point::default();
        self.pan_drag_start = None;
        cx.notify();
    }

    fn compute_fit_percent(&self) -> Option<u32> {
        let (img_w, img_h) = self.displayed_media_dims()?;
        let bounds = self.viewport_bounds.get();
        let vp_w: f32 = bounds.size.width.into();
        let vp_h: f32 = bounds.size.height.into();
        if vp_w <= 1.0 || vp_h <= 1.0 || img_w == 0 || img_h == 0 {
            return None;
        }
        let scale = (vp_w / img_w as f32).min(vp_h / img_h as f32);
        Some((scale * 100.0).round().max(1.0) as u32)
    }

    fn displayed_media_dims(&self) -> Option<(u32, u32)> {
        let media = self.media.as_ref()?;
        if self.compare_mode == CompareMode::SideBySide && self.media_b.is_some() {
            Some((media.width * 2, media.height))
        } else {
            Some((media.width, media.height))
        }
    }

    fn zoom_menu_label(&self) -> String {
        match self.zoom {
            ViewerZoom::Fit => match self.compute_fit_percent() {
                Some(pct) => format!("Zoom: {pct}% (Fit)"),
                None => "Zoom: Fit".into(),
            },
            ViewerZoom::Percent(pct) => format!("Zoom: {pct}%"),
        }
    }

    /// Map a window cursor position inside `#viewer-canvas` into exact `(x, y)` coordinates
    /// of the displayed frame buffer, accounting for Fit letterboxing or explicit Zoom + Pan.
    fn map_cursor_to_image_xy(&self, pos: Point<Pixels>) -> Option<(u32, u32)> {
        let (disp_w, disp_h) = self.current_display_dims;
        if disp_w == 0 || disp_h == 0 {
            return None;
        }
        let bounds = self.viewport_bounds.get();
        let vp_w: f32 = bounds.size.width.into();
        let vp_h: f32 = bounds.size.height.into();
        if vp_w <= 1.0 || vp_h <= 1.0 {
            return None;
        }

        let rel_x: f32 = (pos.x - bounds.origin.x).into();
        let rel_y: f32 = (pos.y - bounds.origin.y).into();

        let (draw_w, draw_h, off_x, off_y) = match self.zoom {
            ViewerZoom::Fit => {
                let scale = (vp_w / disp_w as f32).min(vp_h / disp_h as f32);
                let dw = disp_w as f32 * scale;
                let dh = disp_h as f32 * scale;
                (dw, dh, (vp_w - dw) * 0.5, (vp_h - dh) * 0.5)
            }
            ViewerZoom::Percent(pct) => {
                let (nat_w, nat_h) = self.displayed_media_dims().unwrap_or((disp_w, disp_h));
                let factor = pct as f32 / 100.0;
                let dw = nat_w as f32 * factor;
                let dh = nat_h as f32 * factor;
                let pan_x: f32 = self.pan_offset.x.into();
                let pan_y: f32 = self.pan_offset.y.into();
                (dw, dh, (vp_w - dw) * 0.5 + pan_x, (vp_h - dh) * 0.5 + pan_y)
            }
        };

        let u = (rel_x - off_x) / draw_w.max(1.0);
        let v = (rel_y - off_y) / draw_h.max(1.0);
        if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
            return None;
        }
        let px_x = ((u * disp_w as f32).floor() as u32).min(disp_w - 1);
        let px_y = ((v * disp_h as f32).floor() as u32).min(disp_h - 1);
        Some((px_x, px_y))
    }

    fn update_pixel_inspector(&mut self, pos: Point<Pixels>) {
        let Some((px_x, px_y)) = self.map_cursor_to_image_xy(pos) else {
            self.hovered_pixel = None;
            return;
        };
        let Some(bgra) = &self.current_display_bgra else {
            self.hovered_pixel = None;
            return;
        };
        let (dw, dh) = self.current_display_dims;
        let src_f32 = self
            .current_raw_a
            .as_ref()
            .filter(|r| r.width == dw && r.height == dh)
            .and_then(|r| r.rgba_f32.as_deref());
        self.hovered_pixel = sample_pixel(bgra, src_f32, dw, dh, px_x, px_y);
    }

    fn update_wipe_from_cursor(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let bounds = self.viewport_bounds.get();
        let vp_w: f32 = bounds.size.width.into();
        if vp_w <= 1.0 {
            return;
        }
        let rel_x: f32 = (pos.x - bounds.origin.x).into();
        let new_x = (rel_x / vp_w).clamp(0.02, 0.98);
        if (new_x - self.wipe_x).abs() > 0.002 {
            self.wipe_x = new_x;
            self.refresh_current_display();
            cx.notify();
        }
    }

    fn scrub_to_position(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(media) = &self.media else {
            return;
        };
        if media.frame_count <= 1 {
            return;
        }
        let bounds = self.scrub_bounds.get();
        let width: f32 = bounds.size.width.into();
        if width <= 1.0 {
            return;
        }
        let rel_x: f32 = (pos.x - bounds.origin.x).into();
        let ratio = (rel_x / width).clamp(0.0, 1.0);
        let target = ((media.frame_count - 1) as f32 * ratio).round() as usize;
        if target != self.current_frame {
            self.stop_playback();
            self.seek_to_frame(target, cx);
        }
    }
}

fn format_fps_display(fps: f64) -> String {
    if (fps - 24000.0 / 1001.0).abs() < 0.01 {
        "23.976".into()
    } else if (fps - 30000.0 / 1001.0).abs() < 0.01 {
        "29.97".into()
    } else if (fps - fps.round()).abs() < 0.01 {
        format!("{}", fps.round() as u32)
    } else {
        format!("{fps:.2}")
    }
}

impl Render for ViewerPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Release evicted RenderImages from GPU atlas safely
        for img in self.pending_drops.drain(..) {
            let _ = window.drop_image(img);
        }

        let theme = cx.theme().clone();
        let ffmpeg_ready = resolve_ffmpeg_path(self.ffmpeg_hint().as_deref()).is_some();
        let has_media = self.media.is_some();
        let has_b = self.media_b.is_some();

        let (progress_ratio, ram_ratio, frame_hud, timecode_hud) = if let Some(media) = &self.media
        {
            let denom = media.frame_count.saturating_sub(1).max(1) as f32;
            let ratio = (self.current_frame as f32 / denom).clamp(0.0, 1.0);
            let ram_cov = (self.raw_cache_a.len() as f32 / media.frame_count.max(1) as f32)
                .clamp(0.0, 1.0);
            let disp_num = media.display_frame_number(self.current_frame);
            let hud = format!(
                "Frame {}  ({} / {})",
                disp_num,
                self.current_frame + 1,
                media.frame_count
            );
            let tc = format_timecode(self.current_frame, self.playback_fps);
            (ratio, ram_cov, hud, tc)
        } else {
            (
                0.0,
                0.0,
                "No media loaded".to_string(),
                "00:00:00:00".to_string(),
            )
        };

        let scrub_bounds_paint = self.scrub_bounds.clone();
        let vp_bounds_paint = self.viewport_bounds.clone();
        let viewer_entity_resize = cx.entity().downgrade();
        let viewer_entity_zoom = cx.entity().downgrade();
        let viewer_entity_color = cx.entity().downgrade();
        let viewer_entity_layer = cx.entity().downgrade();
        let current_zoom = self.zoom;
        let fit_pct = self.compute_fit_percent();
        let zoom_label = self.zoom_menu_label();
        let current_transform = self.grade.transform;
        let exr_layers = self
            .media
            .as_ref()
            .map(|m| m.exr_layers.clone())
            .unwrap_or_default();
        let selected_layer = self.selected_exr_layer.clone();

        let explicit_size: Option<(Pixels, Pixels)> = match (self.zoom, self.displayed_media_dims())
        {
            (ViewerZoom::Percent(pct), Some((w, h))) => {
                let factor = pct as f32 / 100.0;
                Some((
                    px((w as f32 * factor).max(1.0)),
                    px((h as f32 * factor).max(1.0)),
                ))
            }
            _ => None,
        };

        div()
            .id("viewer-panel-root")
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .gap_2()
            .p_4()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                if let Some(first) = paths.paths().first().cloned() {
                    this.open_path(first, window, cx);
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "space" => this.toggle_play(cx),
                    "left" => this.step_backward(cx),
                    "right" => this.step_forward(cx),
                    "home" => this.rewind_to_start(cx),
                    "end" => this.fast_forward_to_end(cx),
                    "0" => this.set_zoom(ViewerZoom::Fit, cx),
                    "1" => this.set_zoom(ViewerZoom::Percent(100), cx),
                    "[" => this.adjust_exposure(-0.5, cx),
                    "]" => this.adjust_exposure(0.5, cx),
                    "s" => this.toggle_scopes(cx),
                    _ => {}
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.is_scrubbing = false;
                    this.is_dragging_wipe = false;
                    this.pan_drag_start = None;
                }),
            )
            // Top Header with Scopes toggle + interactive Zoom Menu
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .pb_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        panel_header("Media Viewer", cx)
                            .pb_0()
                            .border_b_0(),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child({
                                let b = Button::new("vw-toggle-scopes")
                                    .label("Scopes & Inspector")
                                    .icon(IconName::FileSearch)
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_scopes(cx);
                                    }));
                                if self.show_scopes {
                                    b.primary()
                                } else {
                                    b.outline()
                                }
                            })
                            .child(
                                Button::new("vw-zoom-menu")
                                    .label(zoom_label)
                                    .icon(IconName::ZoomIn)
                                    .outline()
                                    .small()
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopRight,
                                        move |mut menu, _, _| {
                                            let fit_item_label = match fit_pct {
                                                Some(pct) => format!("Fit to Window ({pct}%)"),
                                                None => "Fit to Window".into(),
                                            };
                                            let weak = viewer_entity_zoom.clone();
                                            menu = menu.item(
                                                PopupMenuItem::new(fit_item_label)
                                                    .checked(current_zoom == ViewerZoom::Fit)
                                                    .on_click(move |_, _, cx| {
                                                        let _ = weak.update(cx, |this, cx| {
                                                            this.set_zoom(ViewerZoom::Fit, cx);
                                                        });
                                                    }),
                                            );
                                            menu = menu.separator();
                                            for &pct in ZOOM_LEVELS {
                                                let weak = viewer_entity_zoom.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(format!("{pct}%"))
                                                        .checked(
                                                            current_zoom
                                                                == ViewerZoom::Percent(pct),
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            let _ = weak.update(cx, |this, cx| {
                                                                this.set_zoom(
                                                                    ViewerZoom::Percent(pct),
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                );
                                            }
                                            menu
                                        },
                                    ),
                            ),
                    ),
            )
            // Compact Source, Presets & Grade Control Strip
            .child(
                section_card(cx)
                    .py_2()
                    .px_3()
                    .gap_2()
                    // Row 1: Presets + Open A/B + RAM Pre-Cache + Preview Scale
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("vw-open-file")
                                    .label("Open A")
                                    .icon(IconName::Video)
                                    .primary()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_video_or_frame(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("vw-open-seq")
                                    .label("Seq Folder")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_sequence_folder(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("vw-open-b")
                                    .label(if has_b { "Change B" } else { "Compare B" })
                                    .icon(IconName::ArrowRightLeft)
                                    .outline()
                                    .xsmall()
                                    .disabled(!has_media)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_b_source(cx);
                                    })),
                            )
                            .when(has_b, |el| {
                                el.child(
                                    Button::new("vw-clear-b")
                                        .icon(IconName::X)
                                        .tooltip("Close B comparison source")
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.media_b = None;
                                            this.compare_mode = CompareMode::Off;
                                            this.clear_cache_b();
                                            this.invalidate_graded_cache();
                                            this.refresh_current_display();
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(has_media, |el| {
                                let precache_btn = Button::new("vw-ram-cache")
                                    .label(if self.is_precaching {
                                        format!("Stop Cache ({})", self.raw_cache_a.len())
                                    } else {
                                        format!("RAM Cache ({})", self.raw_cache_a.len())
                                    })
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_ram_precache(cx);
                                    }));
                                el.child(if self.is_precaching {
                                    precache_btn.danger()
                                } else {
                                    precache_btn.outline()
                                })
                            })
                            .when_some(self.media.as_ref(), |row, media| {
                                row.child(status_badge(media.codec_label(), BadgeKind::Info, cx))
                                    .child(status_badge(
                                        format!("{}x{}", media.width, media.height),
                                        BadgeKind::Neutral,
                                        cx,
                                    ))
                            })
                            .child(
                                div()
                                    .ml_auto()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .when(!ffmpeg_ready, |el| {
                                        el.child(status_badge(
                                            "No FFmpeg",
                                            BadgeKind::Warning,
                                            cx,
                                        ))
                                    })
                                    .children(PreviewScale::ALL.into_iter().enumerate().map(
                                        |(i, sc)| {
                                            let b = Button::new(("vw-scale", i))
                                                .label(sc.label())
                                                .xsmall()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.set_preview_scale(sc, cx);
                                                }));
                                            if self.preview_scale == sc {
                                                b.primary()
                                            } else {
                                                b.outline()
                                            }
                                        },
                                    )),
                            ),
                    )
                    // Row 2: Color Management, EXR Layer, LUT, Exposure, Gamma, Channels & A/B Compare
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            // EXR Layer selector (shown when EXR has layers)
                            .when(!exr_layers.is_empty(), |el| {
                                let active_layer_label = selected_layer
                                    .clone()
                                    .unwrap_or_else(|| "RGBA".into());
                                let layers_for_menu = exr_layers.clone();
                                let cur_layer = selected_layer.clone();
                                el.child(
                                    Button::new("vw-exr-layer")
                                        .label(format!("EXR: {active_layer_label}"))
                                        .icon(IconName::Layers2)
                                        .outline()
                                        .xsmall()
                                        .dropdown_menu_with_anchor(
                                            Anchor::TopLeft,
                                            move |mut menu, _, _| {
                                                menu = menu.label("EXR Layers / AOVs");
                                                for l in &layers_for_menu {
                                                    let lname = l.name.clone();
                                                    let display = format!(
                                                        "{} ({})",
                                                        l.name,
                                                        l.channels.join(",")
                                                    );
                                                    let is_sel = cur_layer.as_deref()
                                                        == Some(l.name.as_str());
                                                    let weak = viewer_entity_layer.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(display)
                                                            .checked(is_sel)
                                                            .on_click(move |_, _, cx| {
                                                                let _ = weak.update(cx, |this, cx| {
                                                                    this.set_exr_layer(
                                                                        lname.clone(),
                                                                        cx,
                                                                    );
                                                                });
                                                            }),
                                                    );
                                                }
                                                menu
                                            },
                                        ),
                                )
                            })
                            // Color View Transform dropdown (ACES / AgX / Rec.709 / Linear->sRGB / Bypass)
                            .child(
                                Button::new("vw-color-xform")
                                    .label(format!("View: {}", current_transform.short_label()))
                                    .icon(IconName::Palette)
                                    .outline()
                                    .xsmall()
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopLeft,
                                        move |mut menu, _, _| {
                                            menu = menu.label("Color View Transform");
                                            for xform in ColorViewTransform::ALL {
                                                let weak = viewer_entity_color.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(xform.label())
                                                        .checked(current_transform == xform)
                                                        .on_click(move |_, _, cx| {
                                                            let _ = weak.update(cx, |this, cx| {
                                                                this.set_color_transform(xform, cx);
                                                            });
                                                        }),
                                                );
                                            }
                                            menu
                                        },
                                    ),
                            )
                            // .cube LUT controls
                            .child(
                                Button::new("vw-load-lut")
                                    .label(match &self.loaded_lut {
                                        Some(l) => format!("LUT: {}", l.title),
                                        None => ".cube LUT".into(),
                                    })
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pick_cube_lut(cx);
                                    })),
                            )
                            .when(self.loaded_lut.is_some(), |el| {
                                let tog = Button::new("vw-toggle-lut")
                                    .label(if self.grade.lut_enabled { "On" } else { "Off" })
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.grade.lut_enabled = !this.grade.lut_enabled;
                                        this.invalidate_graded_cache();
                                        this.refresh_current_display();
                                        cx.notify();
                                    }));
                                el.child(if self.grade.lut_enabled {
                                    tog.primary()
                                } else {
                                    tog.ghost()
                                })
                                .child(
                                    Button::new("vw-clear-lut")
                                        .icon(IconName::X)
                                        .tooltip("Unload .cube LUT")
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.loaded_lut = None;
                                            this.invalidate_graded_cache();
                                            this.refresh_current_display();
                                            cx.notify();
                                        })),
                                )
                            })
                            // Exposure EV (- / value reset / +)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .child(
                                        Button::new("vw-ev-dn")
                                            .label("-")
                                            .outline()
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.adjust_exposure(-0.5, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("vw-ev-reset")
                                            .label(format!("{:+.1} EV", self.grade.exposure_ev))
                                            .tooltip("Click to reset Exposure to 0.0 EV ([ / ])")
                                            .ghost()
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.reset_exposure(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("vw-ev-up")
                                            .label("+")
                                            .outline()
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.adjust_exposure(0.5, cx);
                                            })),
                                    ),
                            )
                            // Gamma (- / value reset / +)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .child(
                                        Button::new("vw-gam-dn")
                                            .label("-")
                                            .outline()
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.adjust_gamma(-0.1, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("vw-gam-reset")
                                            .label(format!("γ {:.1}", self.grade.gamma))
                                            .tooltip("Click to reset Gamma to 1.0")
                                            .ghost()
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.reset_gamma(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("vw-gam-up")
                                            .label("+")
                                            .outline()
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.adjust_gamma(0.1, cx);
                                            })),
                                    ),
                            )
                            // Channel Isolation (RGB / R / G / B / A / Y)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.))
                                    .children(ChannelView::ALL.into_iter().enumerate().map(
                                        |(i, ch)| {
                                            let b = Button::new(("vw-ch", i))
                                                .label(ch.label())
                                                .xsmall()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.set_channel(ch, cx);
                                                }));
                                            if self.grade.channel == ch {
                                                b.primary()
                                            } else {
                                                b.outline()
                                            }
                                        },
                                    )),
                            )
                            // A/B Compare mode selector (shown when B is loaded)
                            .when(has_b, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(2.))
                                        .ml_auto()
                                        .children(CompareMode::ALL.into_iter().enumerate().map(
                                            |(i, cm)| {
                                                let b = Button::new(("vw-cmp", i))
                                                    .label(cm.label())
                                                    .xsmall()
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.set_compare_mode(cm, cx);
                                                    }));
                                                if self.compare_mode == cm {
                                                    b.primary()
                                                } else {
                                                    b.outline()
                                                }
                                            },
                                        ))
                                        .when(self.compare_mode == CompareMode::Difference, |d| {
                                            d.child(
                                                Button::new("vw-diff-gain")
                                                    .label(format!("{}x", self.diff_gain as u32))
                                                    .tooltip("Cycle Difference boost gain (1x / 4x / 8x)")
                                                    .outline()
                                                    .xsmall()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.diff_gain = if this.diff_gain < 2.0 {
                                                            4.0
                                                        } else if this.diff_gain < 6.0 {
                                                            8.0
                                                        } else {
                                                            1.0
                                                        };
                                                        this.invalidate_graded_cache();
                                                        this.refresh_current_display();
                                                        cx.notify();
                                                    })),
                                            )
                                        }),
                                )
                            }),
                    )
                    // Row 3: Unified Viewer Presets
                    .child({
                        let presets_menu = self.presets.clone();
                        let selected_preset = self.selected_preset.clone();
                        let preset_btn_label = selected_preset
                            .as_deref()
                            .unwrap_or("Select Preset...")
                            .to_string();
                        let vw_entity_presets = cx.entity().downgrade();
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(field_label("Presets:", cx))
                            .child(
                                Button::new("vw-presets-menu")
                                    .label(format!("{preset_btn_label} ▾"))
                                    .outline()
                                    .small()
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopLeft,
                                        move |mut menu, _, _| {
                                            menu = menu.label("Saved Viewer Presets");
                                            if presets_menu.is_empty() {
                                                menu = menu.item(
                                                    PopupMenuItem::new("No saved presets")
                                                        .disabled(true),
                                                );
                                            } else {
                                                for p in &presets_menu {
                                                    let p_clone = p.clone();
                                                    let active = selected_preset.as_deref()
                                                        == Some(p.name.as_str());
                                                    let weak = vw_entity_presets.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(p.name.clone())
                                                            .checked(active)
                                                            .on_click(move |_, window, cx| {
                                                                let _ = weak.update(
                                                                    cx,
                                                                    |this, cx| {
                                                                        this.apply_preset(
                                                                            &p_clone, window, cx,
                                                                        );
                                                                    },
                                                                );
                                                            }),
                                                    );
                                                }
                                            }
                                            menu
                                        },
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .ml_auto()
                                    .child(
                                        div()
                                            .w(px(140.))
                                            .child(Input::new(&self.preset_name_input).small()),
                                    )
                                    .child(
                                        Button::new("vw-save-preset")
                                            .label("Save")
                                            .icon(IconName::Save)
                                            .outline()
                                            .small()
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_preset(window, cx);
                                            })),
                                    )
                                    .when(self.selected_preset.is_some(), |el| {
                                        el.child(
                                            Button::new("vw-del-preset")
                                                .icon(IconName::Trash)
                                                .tooltip("Delete selected preset")
                                                .ghost()
                                                .small()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.delete_selected_preset(cx);
                                                })),
                                        )
                                    }),
                            )
                    }),
            )
            // Center Area: Viewport Canvas + Optional Collapsible Scopes & Pixel Inspector Drawer
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(240.))
                    .gap_3()
                    // Main Viewport Canvas
                    .child(
                        div()
                            .id("viewer-canvas")
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .rounded_lg()
                            .bg(gpui_kit::rgb(0x111111))
                            .border_1()
                            .border_color(theme.border)
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                    window.focus(&this.focus_handle, cx);
                                    if this.compare_mode == CompareMode::Wipe
                                        && this.media_b.is_some()
                                    {
                                        if ev.click_count >= 2 {
                                            this.wipe_x = 0.5;
                                            this.refresh_current_display();
                                            cx.notify();
                                        } else {
                                            this.is_dragging_wipe = true;
                                            this.update_wipe_from_cursor(ev.position, cx);
                                        }
                                    } else if ev.click_count >= 2 {
                                        this.pan_offset = Point::default();
                                        this.pan_drag_start = None;
                                        cx.notify();
                                    } else if matches!(this.zoom, ViewerZoom::Percent(_)) {
                                        this.pan_drag_start = Some((ev.position, this.pan_offset));
                                    }
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                if this.is_dragging_wipe {
                                    this.update_wipe_from_cursor(ev.position, cx);
                                    return;
                                }
                                if let Some((start_mouse, start_pan)) = this.pan_drag_start {
                                    this.pan_offset = Point {
                                        x: start_pan.x + (ev.position.x - start_mouse.x),
                                        y: start_pan.y + (ev.position.y - start_mouse.y),
                                    };
                                    cx.notify();
                                    return;
                                }
                                if !this.is_playing && this.current_display_bgra.is_some() {
                                    this.update_pixel_inspector(ev.position);
                                    cx.notify();
                                }
                            }))
                            // Track live viewport size so Fit zoom & Pixel Inspector stay accurate on resize
                            .child(
                                canvas(
                                    |bounds, _, _| bounds,
                                    move |bounds, _, _, cx| {
                                        let prev = vp_bounds_paint.get();
                                        let dw: f32 =
                                            (bounds.size.width - prev.size.width).into();
                                        let dh: f32 =
                                            (bounds.size.height - prev.size.height).into();
                                        let dx: f32 = (bounds.origin.x - prev.origin.x).into();
                                        let dy: f32 = (bounds.origin.y - prev.origin.y).into();
                                        if dw.abs() > 0.5
                                            || dh.abs() > 0.5
                                            || dx.abs() > 0.5
                                            || dy.abs() > 0.5
                                        {
                                            vp_bounds_paint.set(bounds);
                                            let _ = viewer_entity_resize.update(cx, |_, cx| {
                                                cx.notify();
                                            });
                                        }
                                    },
                                )
                                .absolute()
                                .inset_0(),
                            )
                            .child(if let Some(frame_img) = &self.current_image {
                                if let Some((w, h)) = explicit_size {
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .overflow_hidden()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .relative()
                                                .left(self.pan_offset.x)
                                                .top(self.pan_offset.y)
                                                .w(w)
                                                .h(h)
                                                .child(
                                                    img(ImageSource::Render(frame_img.clone()))
                                                        .w(w)
                                                        .h(h)
                                                        .object_fit(ObjectFit::Fill),
                                                ),
                                        )
                                        .into_any_element()
                                } else {
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            img(ImageSource::Render(frame_img.clone()))
                                                .size_full()
                                                .object_fit(ObjectFit::Contain),
                                        )
                                        .into_any_element()
                                }
                            } else if self.is_loading_frame {
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("Decoding frame...")
                                    .into_any_element()
                            } else {
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_2()
                                    .p_6()
                                    .child(
                                        div()
                                            .text_color(theme.muted_foreground)
                                            .child(IconName::MonitorPlay),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(gpui_kit::rgb(0xCCCCCC))
                                            .child("Drop a video file or EXR/image sequence here"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(gpui_kit::rgb(0x888888))
                                            .child("Supports ProRes/MP4/MOV, MultiLayer OpenEXR AOVs, ACES/AgX, .cube LUTs, A/B Wipe & Live Scopes"),
                                    )
                                    .into_any_element()
                            })
                            // Top HUD overlays
                            .when_some(self.media.as_ref(), |el, media| {
                                let a_title = if let Some(mb) = &self.media_b
                                    && self.compare_mode != CompareMode::Off
                                {
                                    format!(
                                        "A: {}  |  B: {} ({})",
                                        media.title,
                                        mb.title,
                                        self.compare_mode.label()
                                    )
                                } else {
                                    media.title.clone()
                                };
                                el.child(
                                    div()
                                        .absolute()
                                        .top_2()
                                        .left_3()
                                        .px_2()
                                        .py(px(3.))
                                        .rounded_sm()
                                        .bg(gpui_kit::black().opacity(0.68))
                                        .text_xs()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_color(gpui_kit::rgb(0xE8E8E8))
                                        .child(a_title),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .top_2()
                                        .right_3()
                                        .px_2()
                                        .py(px(3.))
                                        .rounded_sm()
                                        .bg(gpui_kit::black().opacity(0.68))
                                        .text_xs()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_color(gpui_kit::rgb(0xE8E8E8))
                                        .child(format!(
                                            "{} · {} fps · {}",
                                            timecode_hud,
                                            format_fps_display(self.playback_fps),
                                            self.grade.transform.short_label()
                                        )),
                                )
                            })
                            // Live bottom-left Pixel Inspector HUD pill on hover
                            .when_some(self.hovered_pixel.as_ref(), |el, px_sample| {
                                let [r8, g8, b8, _] = px_sample.display_rgba8;
                                let [rf, gf, bf, af] = px_sample.source_rgba_f32;
                                let swatch_u32 = ((r8 as u32) << 16)
                                    | ((g8 as u32) << 8)
                                    | (b8 as u32);
                                let float_tag = if px_sample.is_hdr_source {
                                    "HDR"
                                } else {
                                    "f32"
                                };
                                el.child(
                                    div()
                                        .absolute()
                                        .bottom_2()
                                        .left_3()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .px_2()
                                        .py(px(3.))
                                        .rounded_sm()
                                        .bg(gpui_kit::black().opacity(0.76))
                                        .child(
                                            div()
                                                .size(px(12.))
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(gpui_kit::rgb(0x888888))
                                                .bg(gpui_kit::rgb(swatch_u32)),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_color(gpui_kit::rgb(0xE8E8E8))
                                                .child(format!(
                                                    "({},{}) {} RGB({},{},{}) {float_tag}({:.3},{:.3},{:.3},a:{:.2}) Y:{:.3}",
                                                    px_sample.x,
                                                    px_sample.y,
                                                    px_sample.hex,
                                                    r8,
                                                    g8,
                                                    b8,
                                                    rf,
                                                    gf,
                                                    bf,
                                                    af,
                                                    px_sample.luma
                                                )),
                                        ),
                                )
                            }),
                    )
                    // Collapsible Right-Hand Scopes & Pixel Inspector Drawer
                    .when(self.show_scopes, |row| {
                        row.child(
                            section_card(cx)
                                .w(px(288.))
                                .h_full()
                                .min_h_0()
                                .p_3()
                                .gap_2()
                                .child(
                                    div()
                                        .id("vw-scopes-scroll")
                                        .flex_1()
                                        .min_h_0()
                                        .flex()
                                        .flex_col()
                                        .gap_3()
                                        .overflow_y_scrollbar()
                                        // Pixel Inspector Card
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .p_2()
                                                .rounded_md()
                                                .bg(theme.background)
                                                .border_1()
                                                .border_color(theme.border)
                                                .child(section_title("Pixel Inspector", cx))
                                                .child(if let Some(p) = &self.hovered_pixel {
                                                    let [r8, g8, b8, a8] = p.display_rgba8;
                                                    let [rf, gf, bf, af] = p.source_rgba_f32;
                                                    let sw = ((r8 as u32) << 16)
                                                        | ((g8 as u32) << 8)
                                                        | (b8 as u32);
                                                    div()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(
                                                            div()
                                                                .flex()
                                                                .items_center()
                                                                .gap_2()
                                                                .child(
                                                                    div()
                                                                        .size(px(20.))
                                                                        .rounded_sm()
                                                                        .border_1()
                                                                        .border_color(theme.border)
                                                                        .bg(gpui_kit::rgb(sw)),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_xs()
                                                                        .font_family(
                                                                            theme.mono_font_family
                                                                                .clone(),
                                                                        )
                                                                        .text_color(theme.foreground)
                                                                        .child(format!(
                                                                            "X:{} Y:{}  {}",
                                                                            p.x, p.y, p.hex
                                                                        )),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .font_family(
                                                                    theme.mono_font_family.clone(),
                                                                )
                                                                .text_color(theme.muted_foreground)
                                                                .child(format!(
                                                                    "8-bit: R:{r8} G:{g8} B:{b8} A:{a8}"
                                                                )),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .font_family(
                                                                    theme.mono_font_family.clone(),
                                                                )
                                                                .text_color(theme.muted_foreground)
                                                                .child(format!(
                                                                    "{}: {:.3}, {:.3}, {:.3}, {:.2}",
                                                                    if p.is_hdr_source {
                                                                        "Linear"
                                                                    } else {
                                                                        "Float"
                                                                    },
                                                                    rf,
                                                                    gf,
                                                                    bf,
                                                                    af
                                                                )),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .font_family(
                                                                    theme.mono_font_family.clone(),
                                                                )
                                                                .text_color(theme.muted_foreground)
                                                                .child(format!(
                                                                    "Luma Y: {:.4}",
                                                                    p.luma
                                                                )),
                                                        )
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child("Hover over the viewport to inspect pixel values.")
                                                        .into_any_element()
                                                }),
                                        )
                                        // Histogram
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(section_title("RGB + Luma Histogram", cx))
                                                .child(if let Some(sc) = &self.scopes_images {
                                                    div()
                                                        .w_full()
                                                        .h(px(116.))
                                                        .rounded_md()
                                                        .overflow_hidden()
                                                        .border_1()
                                                        .border_color(theme.border)
                                                        .child(
                                                            img(ImageSource::Render(
                                                                sc.histogram.clone(),
                                                            ))
                                                            .size_full()
                                                            .object_fit(ObjectFit::Fill),
                                                        )
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .h(px(90.))
                                                        .rounded_md()
                                                        .bg(theme.background)
                                                        .border_1()
                                                        .border_color(theme.border)
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child("Load media to view histogram")
                                                        .into_any_element()
                                                }),
                                        )
                                        // Waveform Monitor
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(section_title("RGB Waveform (0-100 IRE)", cx))
                                                .child(if let Some(sc) = &self.scopes_images {
                                                    div()
                                                        .w_full()
                                                        .h(px(124.))
                                                        .rounded_md()
                                                        .overflow_hidden()
                                                        .border_1()
                                                        .border_color(theme.border)
                                                        .child(
                                                            img(ImageSource::Render(
                                                                sc.waveform.clone(),
                                                            ))
                                                            .size_full()
                                                            .object_fit(ObjectFit::Fill),
                                                        )
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .h(px(90.))
                                                        .rounded_md()
                                                        .bg(theme.background)
                                                        .border_1()
                                                        .border_color(theme.border)
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child("Load media to view waveform")
                                                        .into_any_element()
                                                }),
                                        )
                                        // Vectorscope
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(section_title("Rec.709 Vectorscope", cx))
                                                .child(if let Some(sc) = &self.scopes_images {
                                                    div()
                                                        .w_full()
                                                        .flex()
                                                        .justify_center()
                                                        .child(
                                                            div()
                                                                .size(px(176.))
                                                                .rounded_md()
                                                                .overflow_hidden()
                                                                .border_1()
                                                                .border_color(theme.border)
                                                                .child(
                                                                    img(ImageSource::Render(
                                                                        sc.vectorscope.clone(),
                                                                    ))
                                                                    .size_full()
                                                                    .object_fit(ObjectFit::Fill),
                                                                ),
                                                        )
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .h(px(90.))
                                                        .rounded_md()
                                                        .bg(theme.background)
                                                        .border_1()
                                                        .border_color(theme.border)
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child("Load media to view vectorscope")
                                                        .into_any_element()
                                                }),
                                        ),
                                ),
                        )
                    }),
            )
            // Timeline Scrubber & Transport Deck
            .child(
                section_card(cx)
                    .gap_2()
                    .py_2()
                    .px_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(
                                        div()
                                            .text_color(theme.foreground)
                                            .child(frame_hud),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme.muted_foreground)
                                            .child(format!(
                                                "TC {timecode_hud} · RAM {}/{}",
                                                self.raw_cache_a.len(),
                                                MAX_RAM_CACHED_FRAMES
                                            )),
                                    ),
                            )
                            // Clickable / draggable timeline scrubber bar with RAM-cache indicator
                            .child(
                                div()
                                    .id("viewer-scrubber")
                                    .relative()
                                    .w_full()
                                    .h(px(18.))
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                            window.focus(&this.focus_handle, cx);
                                            this.is_scrubbing = true;
                                            this.scrub_to_position(ev.position, cx);
                                        }),
                                    )
                                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                        if this.is_scrubbing {
                                            this.scrub_to_position(ev.position, cx);
                                        }
                                    }))
                                    .child(
                                        canvas(
                                            |bounds, _, _| bounds,
                                            move |bounds, _, _, _| {
                                                scrub_bounds_paint.set(bounds);
                                            },
                                        )
                                        .absolute()
                                        .inset_0(),
                                    )
                                    .child(
                                        div()
                                            .relative()
                                            .w_full()
                                            .h(px(6.))
                                            .rounded_full()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(theme.border)
                                            .overflow_hidden()
                                            // Subtle emerald RAM cache coverage fill
                                            .child(
                                                div()
                                                    .absolute()
                                                    .top_0()
                                                    .left_0()
                                                    .h_full()
                                                    .w(relative(ram_ratio))
                                                    .bg(theme.success.opacity(0.32)),
                                            )
                                            // Primary playhead progress fill
                                            .child(
                                                div()
                                                    .absolute()
                                                    .top_0()
                                                    .left_0()
                                                    .h_full()
                                                    .w(relative(progress_ratio))
                                                    .bg(theme.primary),
                                            ),
                                    ),
                            ),
                    )
                    // Transport Buttons + Framerate Selector Row
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("vw-rewind")
                                            .icon(IconName::SkipBack)
                                            .tooltip("Rewind to start (Home)")
                                            .outline()
                                            .small()
                                            .disabled(!has_media)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.rewind_to_start(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("vw-step-back")
                                            .icon(IconName::StepBack)
                                            .tooltip("Step backward 1 frame (Left Arrow)")
                                            .outline()
                                            .small()
                                            .disabled(!has_media)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.step_backward(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("vw-play-pause")
                                            .label(if self.is_playing { "Pause" } else { "Play" })
                                            .icon(if self.is_playing {
                                                IconName::Pause
                                            } else {
                                                IconName::Play
                                            })
                                            .tooltip("Play / Pause (Space)")
                                            .primary()
                                            .small()
                                            .disabled(!has_media)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_play(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("vw-step-fwd")
                                            .icon(IconName::StepForward)
                                            .tooltip("Step forward 1 frame (Right Arrow)")
                                            .outline()
                                            .small()
                                            .disabled(!has_media)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.step_forward(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("vw-ffwd")
                                            .icon(IconName::SkipForward)
                                            .tooltip("Fast forward to end (End)")
                                            .outline()
                                            .small()
                                            .disabled(!has_media)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.fast_forward_to_end(cx);
                                            })),
                                    )
                                    .child({
                                        let b = Button::new("vw-loop")
                                            .icon(IconName::Repeat)
                                            .tooltip("Toggle Loop Playback")
                                            .small()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.loop_playback = !this.loop_playback;
                                                cx.notify();
                                            }));
                                        if self.loop_playback {
                                            b.primary()
                                        } else {
                                            b.ghost()
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .child(field_label("FPS:", cx))
                                    .children(FPS_PRESETS.iter().enumerate().map(
                                        |(i, &(label, val))| {
                                            let is_active =
                                                (self.playback_fps - val).abs() < 0.05;
                                            let b = Button::new(("vw-fps", i))
                                                .label(label)
                                                .xsmall()
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.set_fps(val, window, cx);
                                                }));
                                            if is_active { b.primary() } else { b.outline() }
                                        },
                                    ))
                                    .child(
                                        div()
                                            .w(px(62.))
                                            .ml_1()
                                            .child(Input::new(&self.fps_input).small()),
                                    )
                                    .child(
                                        Button::new("vw-apply-fps")
                                            .label("Set")
                                            .outline()
                                            .xsmall()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.apply_fps_input(cx);
                                            })),
                                    ),
                            ),
                    ),
            )
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}
