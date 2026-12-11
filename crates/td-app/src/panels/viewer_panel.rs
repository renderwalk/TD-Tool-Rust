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
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::{Frame, RgbaImage};

use td_core::config::AppConfig;
use td_core::viewer::{
    DecodedFrame, FPS_PRESETS, MediaInfo, MediaKind, PreviewScale, StreamEvent,
    decode_single_frame, format_timecode, open_media, resolve_ffmpeg_path, send_stream_event,
    stream_video_frames,
};

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, panel_header, section_card, status_badge,
};

const MAX_CACHED_FRAMES: usize = 96;
const ZOOM_LEVELS: &[u16] = &[200, 150, 100, 75, 50, 25];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewerZoom {
    Fit,
    Percent(u16),
}

pub struct ViewerPanel {
    config: Arc<Mutex<AppConfig>>,
    focus_handle: FocusHandle,

    media: Option<MediaInfo>,
    current_frame: usize,
    pub is_playing: bool,
    loop_playback: bool,
    preview_scale: PreviewScale,
    zoom: ViewerZoom,
    playback_fps: f64,
    fps_input: Entity<InputState>,

    // Bounded LRU GPU RenderImage cache + drop queue to free VRAM safely
    frame_cache: HashMap<usize, Arc<RenderImage>>,
    cache_order: VecDeque<usize>,
    pending_drops: Vec<Arc<RenderImage>>,
    current_image: Option<Arc<RenderImage>>,
    is_loading_frame: bool,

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
        let fps_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("24")
                .default_value("24")
        });

        let sub = cx.subscribe_in(
            &fps_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.apply_fps_input(cx);
                }
            },
        );

        Self {
            config,
            focus_handle,
            media: None,
            current_frame: 0,
            is_playing: false,
            loop_playback: true,
            preview_scale: PreviewScale::Fit1080p,
            zoom: ViewerZoom::Fit,
            playback_fps: 24.0,
            fps_input,
            frame_cache: HashMap::new(),
            cache_order: VecDeque::new(),
            pending_drops: Vec::new(),
            current_image: None,
            is_loading_frame: false,
            playback_cancel: None,
            seek_generation: 0,
            scrub_bounds: Rc::new(Cell::new(Bounds::default())),
            is_scrubbing: false,
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            pan_offset: Point::default(),
            pan_drag_start: None,
            feedback: None,
            _subscriptions: vec![sub],
        }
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

    fn clear_cache(&mut self) {
        for (_, img) in self.frame_cache.drain() {
            self.pending_drops.push(img);
        }
        self.cache_order.clear();
        if let Some(cur) = self.current_image.take() {
            self.pending_drops.push(cur);
        }
    }

    fn cache_decoded_frame(&mut self, decoded: DecodedFrame) -> Option<Arc<RenderImage>> {
        let idx = decoded.index;
        let rgba = RgbaImage::from_raw(decoded.width, decoded.height, decoded.bgra)?;
        let render_img = Arc::new(RenderImage::new(vec![Frame::new(rgba)]));

        if let Some(prev) = self.frame_cache.insert(idx, render_img.clone()) {
            self.pending_drops.push(prev);
        } else {
            self.cache_order.push_back(idx);
            // Evict frames behind the playhead first so upcoming lookahead frames are never dropped
            while self.frame_cache.len() > MAX_CACHED_FRAMES {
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

    fn seek_to_frame(&mut self, target: usize, cx: &mut Context<Self>) {
        let Some(media) = self.media.clone() else {
            return;
        };
        let clamped = target.min(media.frame_count.saturating_sub(1));
        self.current_frame = clamped;

        if let Some(cached) = self.frame_cache.get(&clamped).cloned() {
            self.current_image = Some(cached);
            self.is_loading_frame = false;
            cx.notify();
            return;
        }

        self.seek_generation = self.seek_generation.wrapping_add(1);
        let generation = self.seek_generation;
        let scale = self.preview_scale;
        let ffmpeg_hint = self.ffmpeg_hint();
        self.is_loading_frame = true;
        cx.notify();

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let res = decode_single_frame(&media, clamped, scale, ffmpeg_hint.as_deref());
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(res) => {
                        let _ = this.update(cx, |this, cx| {
                            if this.seek_generation != generation {
                                return;
                            }
                            this.is_loading_frame = false;
                            match res {
                                Ok(decoded) => {
                                    if let Some(img) = this.cache_decoded_frame(decoded) {
                                        this.current_image = Some(img);
                                    }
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
            cx.notify();
            return;
        }
        let Some(media) = self.media.clone() else {
            return;
        };
        if media.frame_count <= 1 {
            return;
        }

        // If parked on the final frame, restart from beginning automatically
        if self.current_frame >= media.frame_count - 1 {
            self.current_frame = 0;
        }

        self.is_playing = true;
        self.feedback = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.playback_cancel = Some(cancel.clone());

        let start_frame = self.current_frame;
        let scale = self.preview_scale;
        let ffmpeg_hint = self.ffmpeg_hint();
        // Bounded channel keeps natural backpressure (~12 frames ahead) and prevents cache thrashing
        let (tx, rx) = mpsc::sync_channel::<StreamEvent>(12);

        // Spawn background producer (streaming FFmpeg for videos, sequential decode for sequences)
        let producer_media = media.clone();
        let producer_cancel = cancel.clone();
        let producer_loop = self.loop_playback;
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
                    match decode_single_frame(&producer_media, idx, scale, None) {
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

                    // Pull frames only up to a healthy lookahead window (~16 frames ahead of playhead)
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
                                if let Some(img) = this.frame_cache.get(&n).cloned() {
                                    this.current_frame = n;
                                    this.current_image = Some(img);
                                    advanced = true;
                                } else if producer_done {
                                    // Stream reached real EOF slightly before estimated frame count
                                    if let Some(media) = &mut this.media {
                                        media.frame_count = this.current_frame + 1;
                                    }
                                    if this.loop_playback {
                                        this.current_frame = 0;
                                        if let Some(img) = this.frame_cache.get(&0).cloned() {
                                            this.current_image = Some(img);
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

    /// Compute the current Fit-to-Window zoom percentage from measured viewport bounds and native media size.
    fn compute_fit_percent(&self) -> Option<u32> {
        let media = self.media.as_ref()?;
        let bounds = self.viewport_bounds.get();
        let vp_w: f32 = bounds.size.width.into();
        let vp_h: f32 = bounds.size.height.into();
        if vp_w <= 1.0 || vp_h <= 1.0 || media.width == 0 || media.height == 0 {
            return None;
        }
        let scale = (vp_w / media.width as f32).min(vp_h / media.height as f32);
        Some((scale * 100.0).round().max(1.0) as u32)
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

        let (progress_ratio, frame_hud, timecode_hud) = if let Some(media) = &self.media {
            let denom = media.frame_count.saturating_sub(1).max(1) as f32;
            let ratio = (self.current_frame as f32 / denom).clamp(0.0, 1.0);
            let disp_num = media.display_frame_number(self.current_frame);
            let hud = format!(
                "Frame {}  ({} / {})",
                disp_num,
                self.current_frame + 1,
                media.frame_count
            );
            let tc = format_timecode(self.current_frame, self.playback_fps);
            (ratio, hud, tc)
        } else {
            (0.0, "No media loaded".to_string(), "00:00:00:00".to_string())
        };

        let scrub_bounds_paint = self.scrub_bounds.clone();
        let vp_bounds_paint = self.viewport_bounds.clone();
        let viewer_entity_resize = cx.entity().downgrade();
        let viewer_entity_menu = cx.entity().downgrade();
        let current_zoom = self.zoom;
        let fit_pct = self.compute_fit_percent();
        let zoom_label = self.zoom_menu_label();

        // Precompute fixed pixel dimensions when user selects an explicit zoom percentage
        let explicit_size: Option<(Pixels, Pixels)> = match (self.zoom, self.media.as_ref()) {
            (ViewerZoom::Percent(pct), Some(media)) => {
                let factor = pct as f32 / 100.0;
                Some((
                    px((media.width as f32 * factor).max(1.0)),
                    px((media.height as f32 * factor).max(1.0)),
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
            .gap_3()
            .p_5()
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
                    _ => {}
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.is_scrubbing = false;
                    this.pan_drag_start = None;
                }),
            )
            // Top Header with interactive Zoom Menu in top-right corner
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .pb_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        panel_header(
                            "Media Viewer",
                            "Inspect QuickTime ProRes, MP4/MOV/MKV videos, and numbered image sequences with frame-accurate transport & FPS control.",
                            cx,
                        )
                        .pb_0()
                        .border_b_0(),
                    )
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
                                    let weak = viewer_entity_menu.clone();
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
                                        let weak = viewer_entity_menu.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(format!("{pct}%"))
                                                .checked(current_zoom == ViewerZoom::Percent(pct))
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
            )
            // Source & Metadata Toolbar
            .child(
                section_card(cx)
                    .py_3()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("vw-open-file")
                                    .label("Open Video / Frame")
                                    .icon(IconName::Video)
                                    .primary()
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_video_or_frame(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("vw-open-seq")
                                    .label("Open Sequence Folder")
                                    .icon(IconName::FolderOpen)
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_sequence_folder(window, cx);
                                    })),
                            )
                            // Media info badges
                            .when_some(self.media.as_ref(), |row, media| {
                                row.child(status_badge(media.codec_label(), BadgeKind::Info, cx))
                                    .child(status_badge(
                                        format!("{}x{}", media.width, media.height),
                                        BadgeKind::Neutral,
                                        cx,
                                    ))
                                    .child(status_badge(
                                        format!(
                                            "{} frames ({}..{})",
                                            media.frame_count,
                                            media.first_display_frame(),
                                            media.last_display_frame()
                                        ),
                                        BadgeKind::Neutral,
                                        cx,
                                    ))
                            })
                            .child(
                                div()
                                    .ml_auto()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(if ffmpeg_ready {
                                        status_badge("FFmpeg Ready", BadgeKind::Success, cx)
                                    } else {
                                        status_badge(
                                            "Sequences Built-In · Video Needs FFmpeg",
                                            BadgeKind::Warning,
                                            cx,
                                        )
                                    })
                                    .child(
                                        div().flex().items_center().gap_1().children(
                                            PreviewScale::ALL.into_iter().enumerate().map(
                                                |(i, sc)| {
                                                    let b = Button::new(("vw-scale", i))
                                                        .label(sc.label())
                                                        .xsmall()
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.set_preview_scale(sc, cx);
                                                            },
                                                        ));
                                                    if self.preview_scale == sc {
                                                        b.primary()
                                                    } else {
                                                        b.outline()
                                                    }
                                                },
                                            ),
                                        ),
                                    ),
                            ),
                    ),
            )
            // Main Viewport Canvas (stays fixed to window layout; only video image scales inside)
            .child(
                div()
                    .id("viewer-canvas")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h(px(260.))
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
                            if ev.click_count >= 2 {
                                this.pan_offset = Point::default();
                                this.pan_drag_start = None;
                                cx.notify();
                            } else if matches!(this.zoom, ViewerZoom::Percent(_)) {
                                this.pan_drag_start = Some((ev.position, this.pan_offset));
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                        if let Some((start_mouse, start_pan)) = this.pan_drag_start {
                            this.pan_offset = Point {
                                x: start_pan.x + (ev.position.x - start_mouse.x),
                                y: start_pan.y + (ev.position.y - start_mouse.y),
                            };
                            cx.notify();
                        }
                    }))
                    // Track live viewport size so Fit zoom percentage updates as window resizes
                    .child(
                        canvas(
                            |bounds, _, _| bounds,
                            move |bounds, _, _, cx| {
                                let prev = vp_bounds_paint.get();
                                let dw: f32 = (bounds.size.width - prev.size.width).into();
                                let dh: f32 = (bounds.size.height - prev.size.height).into();
                                if dw.abs() > 0.5 || dh.abs() > 0.5 {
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
                                    .child("Drop a video file or image sequence here"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(gpui_kit::rgb(0x888888))
                                    .child("Supports QuickTime ProRes (.mov), MP4, MKV, AVI, WebM, and PNG/EXR/JPEG/TIFF sequences"),
                            )
                            .into_any_element()
                    })
                    // Subtle top-left title HUD when media is loaded
                    .when_some(self.media.as_ref(), |el, media| {
                        el.child(
                            div()
                                .absolute()
                                .top_2()
                                .left_3()
                                .px_2()
                                .py(px(3.))
                                .rounded_sm()
                                .bg(gpui_kit::black().opacity(0.65))
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(gpui_kit::rgb(0xE8E8E8))
                                .child(media.title.clone()),
                        )
                        .child(
                            div()
                                .absolute()
                                .top_2()
                                .right_3()
                                .px_2()
                                .py(px(3.))
                                .rounded_sm()
                                .bg(gpui_kit::black().opacity(0.65))
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(gpui_kit::rgb(0xE8E8E8))
                                .child(format!(
                                    "{} · {} fps",
                                    timecode_hud,
                                    format_fps_display(self.playback_fps)
                                )),
                        )
                    }),
            )
            // Timeline Scrubber & Transport Deck
            .child(
                section_card(cx)
                    .gap_3()
                    .py_3()
                    // Scrubber Track + Frame Readout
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
                                                "TC {timecode_hud} · Cache {}/{}",
                                                self.frame_cache.len(),
                                                MAX_CACHED_FRAMES
                                            )),
                                    ),
                            )
                            // Clickable / draggable timeline scrubber bar
                            .child(
                                div()
                                    .id("viewer-scrubber")
                                    .relative()
                                    .w_full()
                                    .h(px(20.))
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
                                    // Measure bounds cleanly on every paint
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
                                    // Track background
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(6.))
                                            .rounded_full()
                                            .bg(theme.background)
                                            .border_1()
                                            .border_color(theme.border)
                                            .overflow_hidden()
                                            .child(
                                                div()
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
                            .gap_3()
                            // Left: Transport Deck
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
                            // Right: Explicit Framerate Controls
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
