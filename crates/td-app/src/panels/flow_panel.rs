use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use td_core::config::{AppConfig, save_config};
use td_core::flow::{
    FlowEvent, FlowStep, FlowStepKind, FlowStepStatus, FlowWorkflow, run_flow_workflow,
};
use td_core::render_queue::RendererKind;
use td_core::transcoder::default_delivery_specs;

use crate::ui_helpers::{
    BadgeKind, feedback_banner, field_label, log_console, panel_header, section_card,
    section_title, status_badge,
};

pub struct FlowPanel {
    config: Arc<Mutex<AppConfig>>,
    workflows: Vec<FlowWorkflow>,
    active_workflow: FlowWorkflow,
    selected_workflow_name: Option<String>,
    workflow_name_input: Entity<InputState>,

    selected_step_idx: Option<usize>,
    // Inspector override inputs bound to whichever step is selected
    step_label_input: Entity<InputState>,
    override_a_input: Entity<InputState>,
    override_b_input: Entity<InputState>,
    override_c_input: Entity<InputState>,
    override_d_input: Entity<InputState>,

    step_statuses: HashMap<u64, FlowStepStatus>,
    pub is_running: bool,
    cancel_flag: Option<Arc<AtomicBool>>,
    logs: Vec<String>,
    feedback: Option<(String, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl FlowPanel {
    pub fn new(
        config: Arc<Mutex<AppConfig>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let workflows = config.lock().unwrap().workflows.clone();
        let active_workflow = workflows.first().cloned().unwrap_or(FlowWorkflow {
            name: "Custom Flow".into(),
            description: String::new(),
            steps: Vec::new(),
        });
        let selected_workflow_name = Some(active_workflow.name.clone());

        let workflow_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Workflow name..."));
        let step_label_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Step title..."));
        let override_a_input = cx.new(|cx| InputState::new(window, cx).placeholder("Path / value..."));
        let override_b_input = cx.new(|cx| InputState::new(window, cx).placeholder("Path / value..."));
        let override_c_input = cx.new(|cx| InputState::new(window, cx).placeholder("Optional..."));
        let override_d_input = cx.new(|cx| InputState::new(window, cx).placeholder("Optional..."));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &workflow_name_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.save_workflow(window, cx);
                }
            },
        ));
        for inp in [
            &step_label_input,
            &override_a_input,
            &override_b_input,
            &override_c_input,
            &override_d_input,
        ] {
            subs.push(cx.subscribe(inp, |this, _, _: &InputEvent, cx| {
                this.sync_inputs_into_selected_step(cx);
                cx.notify();
            }));
        }

        let mut panel = Self {
            config,
            workflows,
            active_workflow,
            selected_workflow_name,
            workflow_name_input,
            selected_step_idx: None,
            step_label_input,
            override_a_input,
            override_b_input,
            override_c_input,
            override_d_input,
            step_statuses: HashMap::new(),
            is_running: false,
            cancel_flag: None,
            logs: Vec::new(),
            feedback: None,
            _subscriptions: subs,
        };
        if !panel.active_workflow.steps.is_empty() {
            panel.select_step(0, window, cx);
        }
        panel
    }

    fn persist_workflows(&self) {
        if let Ok(mut cfg) = self.config.lock() {
            cfg.workflows = self.workflows.clone();
            let _ = save_config(&cfg);
        }
    }

    fn next_step_id(&self) -> u64 {
        self.active_workflow
            .steps
            .iter()
            .map(|s| s.id)
            .max()
            .unwrap_or(0)
            + 1
    }

    fn load_workflow(&mut self, wf: &FlowWorkflow, window: &mut Window, cx: &mut Context<Self>) {
        self.active_workflow = wf.clone();
        self.selected_workflow_name = Some(wf.name.clone());
        self.step_statuses.clear();
        if !self.active_workflow.steps.is_empty() {
            self.select_step(0, window, cx);
        } else {
            self.selected_step_idx = None;
        }
        self.feedback = Some((format!("Loaded workflow '{}'.", wf.name), false));
        cx.notify();
    }

    fn save_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.workflow_name_input.read(cx).value().trim().to_string();
        let target_name = if name.is_empty() {
            self.active_workflow.name.clone()
        } else {
            name
        };
        if target_name.trim().is_empty() {
            self.feedback = Some(("Enter a workflow name first.".into(), true));
            cx.notify();
            return;
        }
        self.active_workflow.name = target_name.clone();
        if let Some(existing) = self
            .workflows
            .iter_mut()
            .find(|w| w.name.eq_ignore_ascii_case(&target_name))
        {
            *existing = self.active_workflow.clone();
        } else {
            self.workflows.push(self.active_workflow.clone());
        }
        self.selected_workflow_name = Some(target_name.clone());
        self.workflow_name_input
            .update(cx, |st, cx| st.set_value("", window, cx));
        self.persist_workflows();
        self.feedback = Some((format!("Saved workflow '{target_name}'."), false));
        cx.notify();
    }

    fn delete_selected_workflow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.selected_workflow_name.take() else {
            return;
        };
        if self.workflows.len() <= 1 {
            self.feedback = Some(("Keep at least one workflow saved.".into(), true));
            self.selected_workflow_name = Some(name);
            cx.notify();
            return;
        }
        self.workflows.retain(|w| w.name != name);
        self.persist_workflows();
        if let Some(first) = self.workflows.first().cloned() {
            self.load_workflow(&first, window, cx);
        }
        self.feedback = Some((format!("Deleted workflow '{name}'."), false));
        cx.notify();
    }

    fn select_step(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(step) = self.active_workflow.steps.get(idx).cloned() else {
            self.selected_step_idx = None;
            return;
        };
        self.selected_step_idx = Some(idx);
        let (a, b, c, d) = match &step.kind {
            FlowStepKind::CreateProject {
                project_name,
                parent_dir,
                ..
            } => (
                project_name.clone(),
                parent_dir.clone(),
                String::new(),
                String::new(),
            ),
            FlowStepKind::RenderScene {
                scene_file,
                output_dir_override,
                frame_start,
                frame_end,
                ..
            } => (
                scene_file.clone(),
                output_dir_override.clone(),
                frame_start.map(|v| v.to_string()).unwrap_or_default(),
                frame_end.map(|v| v.to_string()).unwrap_or_default(),
            ),
            FlowStepKind::HealthCheck {
                folder_override, ..
            } => (
                folder_override.clone(),
                String::new(),
                String::new(),
                String::new(),
            ),
            FlowStepKind::TranscodeMedia {
                input_override,
                output_dir_override,
                ..
            } => (
                input_override.clone(),
                output_dir_override.clone(),
                String::new(),
                String::new(),
            ),
            FlowStepKind::RenameSequence {
                folder_override, ..
            } => (
                folder_override.clone(),
                String::new(),
                String::new(),
                String::new(),
            ),
            FlowStepKind::SyncFolder {
                source_override,
                target_dir,
                extra_targets,
                ..
            } => (
                source_override.clone(),
                target_dir.clone(),
                extra_targets.join(", "),
                String::new(),
            ),
            FlowStepKind::ValidateDelivery { file_override, .. } => (
                file_override.clone(),
                String::new(),
                String::new(),
                String::new(),
            ),
        };

        self.step_label_input
            .update(cx, |st, cx| st.set_value(step.label, window, cx));
        self.override_a_input
            .update(cx, |st, cx| st.set_value(a, window, cx));
        self.override_b_input
            .update(cx, |st, cx| st.set_value(b, window, cx));
        self.override_c_input
            .update(cx, |st, cx| st.set_value(c, window, cx));
        self.override_d_input
            .update(cx, |st, cx| st.set_value(d, window, cx));
        cx.notify();
    }

    fn sync_inputs_into_selected_step(&mut self, cx: &App) {
        let Some(idx) = self.selected_step_idx else {
            return;
        };
        let Some(step) = self.active_workflow.steps.get_mut(idx) else {
            return;
        };
        step.label = self.step_label_input.read(cx).value().to_string();
        let a = self.override_a_input.read(cx).value().to_string();
        let b = self.override_b_input.read(cx).value().to_string();
        let c = self.override_c_input.read(cx).value().to_string();
        let d = self.override_d_input.read(cx).value().to_string();

        match &mut step.kind {
            FlowStepKind::CreateProject {
                project_name,
                parent_dir,
                ..
            } => {
                *project_name = a;
                *parent_dir = b;
            }
            FlowStepKind::RenderScene {
                scene_file,
                output_dir_override,
                frame_start,
                frame_end,
                ..
            } => {
                *scene_file = a;
                *output_dir_override = b;
                *frame_start = c.trim().parse::<i32>().ok();
                *frame_end = d.trim().parse::<i32>().ok();
            }
            FlowStepKind::HealthCheck {
                folder_override, ..
            } => {
                *folder_override = a;
            }
            FlowStepKind::TranscodeMedia {
                input_override,
                output_dir_override,
                ..
            } => {
                *input_override = a;
                *output_dir_override = b;
            }
            FlowStepKind::RenameSequence {
                folder_override, ..
            } => {
                *folder_override = a;
            }
            FlowStepKind::SyncFolder {
                source_override,
                target_dir,
                extra_targets,
                ..
            } => {
                *source_override = a;
                *target_dir = b;
                *extra_targets = c
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            FlowStepKind::ValidateDelivery { file_override, .. } => {
                *file_override = a;
            }
        }
    }

    fn add_step(&mut self, kind: FlowStepKind, label: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_step_id();
        self.active_workflow.steps.push(FlowStep {
            id,
            label: label.to_string(),
            enabled: true,
            kind,
        });
        let new_idx = self.active_workflow.steps.len() - 1;
        self.select_step(new_idx, window, cx);
    }

    fn pick_path_for_input(
        &mut self,
        target: Entity<InputState>,
        files: bool,
        directories: bool,
        prompt: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files,
            directories,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let p_str = path.display().to_string();
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        target.update(cx, |st, cx| st.set_value(p_str, window, cx));
                        this.sync_inputs_into_selected_step(cx);
                        cx.notify();
                    });
                });
            }
        })
        .detach();
    }

    fn start_flow(&mut self, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }
        if self.active_workflow.steps.is_empty() {
            self.feedback = Some(("Add at least one step to the Flow first.".into(), true));
            cx.notify();
            return;
        }

        self.is_running = true;
        self.logs.clear();
        self.step_statuses.clear();
        for st in &self.active_workflow.steps {
            self.step_statuses.insert(st.id, FlowStepStatus::Pending);
        }
        self.feedback = None;

        let wf = self.active_workflow.clone();
        let cfg = self.config.lock().unwrap().clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        let (tx, rx) = mpsc::channel();

        std::thread::spawn(move || {
            run_flow_workflow(wf, cfg, cancel, tx);
        });

        cx.spawn(async move |this, cx| {
            loop {
                let mut done = false;
                let mut batch = Vec::new();
                while let Ok(ev) = rx.try_recv() {
                    if matches!(ev, FlowEvent::FlowFinished { .. }) {
                        done = true;
                    }
                    batch.push(ev);
                }
                if !batch.is_empty() {
                    let res = this.update(cx, |this, cx| {
                        for ev in batch {
                            match ev {
                                FlowEvent::StepStarted { step_id, .. } => {
                                    this.step_statuses.insert(step_id, FlowStepStatus::Running);
                                }
                                FlowEvent::Log(line) => {
                                    this.logs.push(line);
                                    if this.logs.len() > 3000 {
                                        this.logs.drain(0..300);
                                    }
                                }
                                FlowEvent::StepFinished {
                                    step_id, status, ..
                                } => {
                                    this.step_statuses.insert(step_id, status);
                                }
                                FlowEvent::FlowFinished {
                                    succeeded,
                                    elapsed_secs,
                                } => {
                                    this.is_running = false;
                                    this.cancel_flag = None;
                                    this.feedback = Some((
                                        if succeeded {
                                            format!(
                                                "Flow '{}' completed cleanly in {:.2}s.",
                                                this.active_workflow.name, elapsed_secs
                                            )
                                        } else {
                                            format!(
                                                "Flow '{}' stopped with errors after {:.2}s.",
                                                this.active_workflow.name, elapsed_secs
                                            )
                                        },
                                        !succeeded,
                                    ));
                                }
                            }
                        }
                        cx.notify();
                    });
                    if res.is_err() {
                        break;
                    }
                }
                if done {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(45))
                    .await;
            }
        })
        .detach();

        cx.notify();
    }

    fn stop_flow(&mut self, cx: &mut Context<Self>) {
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
            self.logs.push("[CANCEL] Stopping active flow step...".into());
            cx.notify();
        }
    }
}

impl Render for FlowPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let cfg_snap = self.config.lock().unwrap().clone();
        let workflows = self.workflows.clone();
        let steps_len = self.active_workflow.steps.len();
        let selected_step = self
            .selected_step_idx
            .and_then(|i| self.active_workflow.steps.get(i).cloned());

        div()
            .id("flow-panel-root")
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_5()
            .child(panel_header("Flow — Workflow Builder", cx))
            // Saved Workflows Bar + Add Step Palette
            .child(
                section_card(cx)
                    .py_2()
                    .gap_2()
                    // Row 1: Workflows Dropdown + Save Flow / Delete on right
                    .child({
                        let wf_menu = workflows;
                        let selected_wf = self.selected_workflow_name.clone();
                        let wf_btn_label = selected_wf
                            .as_deref()
                            .unwrap_or("Select Workflow...")
                            .to_string();
                        let flow_entity_wf = cx.entity().downgrade();
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(field_label("Workflows:", cx))
                            .child(
                                Button::new("fl-workflows-menu")
                                    .label(format!("{wf_btn_label} ▾"))
                                    .outline()
                                    .small()
                                    .disabled(self.is_running)
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopLeft,
                                        move |mut menu, _, _| {
                                            menu = menu.label("Saved Workflows");
                                            if wf_menu.is_empty() {
                                                menu = menu.item(
                                                    PopupMenuItem::new("No saved workflows")
                                                        .disabled(true),
                                                );
                                            } else {
                                                for wf in &wf_menu {
                                                    let wf_clone = wf.clone();
                                                    let active = selected_wf.as_deref()
                                                        == Some(wf.name.as_str());
                                                    let weak = flow_entity_wf.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::new(wf.name.clone())
                                                            .checked(active)
                                                            .on_click(move |_, window, cx| {
                                                                let _ = weak.update(
                                                                    cx,
                                                                    |this, cx| {
                                                                        this.load_workflow(
                                                                            &wf_clone, window, cx,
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
                                            .w(px(160.))
                                            .child(Input::new(&self.workflow_name_input).small()),
                                    )
                                    .child(
                                        Button::new("fl-save-wf")
                                            .label("Save Flow")
                                            .icon(IconName::Save)
                                            .outline()
                                            .small()
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_workflow(window, cx);
                                            })),
                                    )
                                    .when(self.selected_workflow_name.is_some(), |el| {
                                        el.child(
                                            Button::new("fl-del-wf")
                                                .icon(IconName::Trash)
                                                .tooltip("Delete selected workflow")
                                                .ghost()
                                                .small()
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.delete_selected_workflow(window, cx);
                                                })),
                                        )
                                    }),
                            )
                    })
                    // Row 2: Add Step Action Strip
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Add Step:", cx))
                            .child(
                                Button::new("fl-add-proj")
                                    .label("+ Project")
                                    .outline()
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_step(
                                            FlowStepKind::CreateProject {
                                                template_name: "3D Project".into(),
                                                project_name: "New_Project".into(),
                                                parent_dir: String::new(),
                                                configure_blend: true,
                                                generate_default_texture: true,
                                            },
                                            "Create Project",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("fl-add-render")
                                    .label("+ Render")
                                    .outline()
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_step(
                                            FlowStepKind::RenderScene {
                                                renderer: RendererKind::Blender,
                                                scene_file: String::new(),
                                                flag_preset_name: "Cycles EXR MultiLayer".into(),
                                                output_dir_override: String::new(),
                                                frame_start: Some(1),
                                                frame_end: Some(24),
                                                skip_verified: true,
                                                max_retries: 2,
                                            },
                                            "Render Scene",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("fl-add-hc")
                                    .label("+ Health Check")
                                    .outline()
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_step(
                                            FlowStepKind::HealthCheck {
                                                preset_name: "Strict VFX Audit".into(),
                                                folder_override: String::new(),
                                                fail_on_issues: true,
                                            },
                                            "Audit Sequence",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("fl-add-tc")
                                    .label("+ Transcode")
                                    .outline()
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_step(
                                            FlowStepKind::TranscodeMedia {
                                                preset_name: "EXR Seq -> 24fps H.264".into(),
                                                input_override: String::new(),
                                                output_dir_override: String::new(),
                                            },
                                            "Transcode Media",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("fl-add-ren")
                                    .label("+ Rename")
                                    .outline()
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_step(
                                            FlowStepKind::RenameSequence {
                                                preset_name: "VFX 4-Digit (1001)".into(),
                                                folder_override: String::new(),
                                            },
                                            "Rename Sequence",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("fl-add-sync")
                                    .label("+ Folder Sync")
                                    .outline()
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_step(
                                            FlowStepKind::SyncFolder {
                                                preset_name: "Safe Backup (XXH3 Verified)".into(),
                                                source_override: String::new(),
                                                target_dir: String::new(),
                                                extra_targets: Vec::new(),
                                            },
                                            "Sync to Destination",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("fl-add-val")
                                    .label("+ Delivery Check")
                                    .outline()
                                    .xsmall()
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_step(
                                            FlowStepKind::ValidateDelivery {
                                                spec_name: "Client Review (1080p H.264 MP4)".into(),
                                                file_override: String::new(),
                                            },
                                            "Validate Delivery",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            // Main 2-column Automator Pipeline + Inspector/Console
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    // Left: Vertical Pipeline Stack
                    .child(
                        section_card(cx)
                            .w(px(470.))
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(section_title(
                                        &format!(
                                            "Pipeline: {} ({} steps)",
                                            self.active_workflow.name, steps_len
                                        ),
                                        cx,
                                    ))
                                    .child(status_badge(
                                        "Auto-Chained Data",
                                        BadgeKind::Info,
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .id("fl-steps-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .p_2()
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .overflow_y_scrollbar()
                                    .child(if self.active_workflow.steps.is_empty() {
                                        div()
                                            .p_4()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Pipeline is empty. Click any '+ Step' button above to build an Automator-style workflow.")
                                            .into_any_element()
                                    } else {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .children(self.active_workflow.steps.iter().enumerate().map(
                                                |(idx, step)| {
                                                    let is_sel = self.selected_step_idx == Some(idx);
                                                    let st = self
                                                        .step_statuses
                                                        .get(&step.id)
                                                        .cloned()
                                                        .unwrap_or(FlowStepStatus::Pending);
                                                    let badge_k = match &st {
                                                        FlowStepStatus::Pending => BadgeKind::Neutral,
                                                        FlowStepStatus::Running => BadgeKind::Info,
                                                        FlowStepStatus::Completed => BadgeKind::Success,
                                                        FlowStepStatus::Failed(_) => BadgeKind::Danger,
                                                        FlowStepStatus::Skipped => BadgeKind::Warning,
                                                    };
                                                    div()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(
                                                            div()
                                                                .id(("fl-step-card", idx))
                                                                .flex()
                                                                .items_center()
                                                                .gap_2()
                                                                .p_2()
                                                                .rounded_md()
                                                                .cursor_pointer()
                                                                .bg(if is_sel {
                                                                    theme.sidebar_accent
                                                                } else {
                                                                    theme.group_box
                                                                })
                                                                .border_1()
                                                                .border_color(if is_sel {
                                                                    theme.primary
                                                                } else {
                                                                    theme.border
                                                                })
                                                                .on_click(cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        this.select_step(
                                                                            idx, window, cx,
                                                                        );
                                                                    },
                                                                ))
                                                                .child(
                                                                    Checkbox::new(("fl-en", idx))
                                                                        .checked(step.enabled)
                                                                        .disabled(self.is_running)
                                                                        .on_click(cx.listener(
                                                                            move |this,
                                                                                  checked: &bool,
                                                                                  _,
                                                                                  cx| {
                                                                                if let Some(s) = this
                                                                                    .active_workflow
                                                                                    .steps
                                                                                    .get_mut(idx)
                                                                                {
                                                                                    s.enabled =
                                                                                        *checked;
                                                                                }
                                                                                cx.notify();
                                                                            },
                                                                        )),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .flex_1()
                                                                        .min_w_0()
                                                                        .flex()
                                                                        .flex_col()
                                                                        .gap(px(2.))
                                                                        .child(
                                                                            div()
                                                                                .flex()
                                                                                .items_center()
                                                                                .gap_2()
                                                                                .child(
                                                                                    div()
                                                                                        .text_xs()
                                                                                        .font_weight(
                                                                                            FontWeight::SEMIBOLD,
                                                                                        )
                                                                                        .text_color(
                                                                                            theme.foreground,
                                                                                        )
                                                                                        .truncate()
                                                                                        .child(format!(
                                                                                            "{}. {}",
                                                                                            idx + 1,
                                                                                            step.label
                                                                                        )),
                                                                                )
                                                                                .child(status_badge(
                                                                                    step.kind
                                                                                        .kind_label(),
                                                                                    BadgeKind::Neutral,
                                                                                    cx,
                                                                                )),
                                                                        )
                                                                        .child(
                                                                            div()
                                                                                .text_xs()
                                                                                .text_color(
                                                                                    theme.muted_foreground,
                                                                                )
                                                                                .truncate()
                                                                                .child(
                                                                                    step.kind
                                                                                        .summary(),
                                                                                ),
                                                                        ),
                                                                )
                                                                .child(status_badge(
                                                                    st.label(),
                                                                    badge_k,
                                                                    cx,
                                                                ))
                                                                .child(
                                                                    div()
                                                                        .flex()
                                                                        .items_center()
                                                                        .gap(px(2.))
                                                                        .when(idx > 0 && !self.is_running, |el| {
                                                                            el.child(
                                                                                Button::new(("fl-up", idx))
                                                                                    .icon(IconName::ArrowUp)
                                                                                    .ghost()
                                                                                    .xsmall()
                                                                                    .on_click(cx.listener(
                                                                                        move |this, _, window, cx| {
                                                                                            if idx > 0 {
                                                                                                this.active_workflow.steps.swap(idx, idx - 1);
                                                                                                this.select_step(idx - 1, window, cx);
                                                                                            }
                                                                                        },
                                                                                    )),
                                                                            )
                                                                        })
                                                                        .when(idx + 1 < steps_len && !self.is_running, |el| {
                                                                            el.child(
                                                                                Button::new(("fl-dn", idx))
                                                                                    .icon(IconName::ArrowDown)
                                                                                    .ghost()
                                                                                    .xsmall()
                                                                                    .on_click(cx.listener(
                                                                                        move |this, _, window, cx| {
                                                                                            if idx + 1 < this.active_workflow.steps.len() {
                                                                                                this.active_workflow.steps.swap(idx, idx + 1);
                                                                                                this.select_step(idx + 1, window, cx);
                                                                                            }
                                                                                        },
                                                                                    )),
                                                                            )
                                                                        })
                                                                        .when(!self.is_running, |el| {
                                                                            el.child(
                                                                                Button::new(("fl-rm", idx))
                                                                                    .icon(IconName::Trash)
                                                                                    .ghost()
                                                                                    .xsmall()
                                                                                    .on_click(cx.listener(
                                                                                        move |this, _, window, cx| {
                                                                                            if idx < this.active_workflow.steps.len() {
                                                                                                this.active_workflow.steps.remove(idx);
                                                                                                if this.active_workflow.steps.is_empty() {
                                                                                                    this.selected_step_idx = None;
                                                                                                    cx.notify();
                                                                                                } else {
                                                                                                    let next = idx.min(this.active_workflow.steps.len() - 1);
                                                                                                    this.select_step(next, window, cx);
                                                                                                }
                                                                                            }
                                                                                        },
                                                                                    )),
                                                                            )
                                                                        }),
                                                                ),
                                                        )
                                                        .when(idx + 1 < steps_len, |el| {
                                                            el.child(
                                                                div()
                                                                    .flex()
                                                                    .justify_center()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        theme.muted_foreground,
                                                                    )
                                                                    .child("↓"),
                                                            )
                                                        })
                                                },
                                            ))
                                            .into_any_element()
                                    }),
                            )
                            .child(if self.is_running {
                                Button::new("fl-stop")
                                    .label("Stop Running Flow")
                                    .icon(IconName::Square)
                                    .danger()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.stop_flow(cx);
                                    }))
                            } else {
                                Button::new("fl-run")
                                    .label(format!("Run Flow ({steps_len} steps)"))
                                    .icon(IconName::Play)
                                    .primary()
                                    .disabled(steps_len == 0)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_flow(cx);
                                    }))
                            }),
                    )
                    // Right: Selected Step Inspector (Presets & Overrides) + Live Flow Console
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .gap_3()
                            // Step Inspector Card
                            .child(
                                section_card(cx)
                                    .gap_2()
                                    .child(section_title(
                                        "Step Preset & Overrides",
                                        cx,
                                    ))
                                    .child(match (self.selected_step_idx, selected_step) {
                                        (Some(idx), Some(step)) => {
                                            self.render_step_inspector(idx, &step, &cfg_snap, cx)
                                                .into_any_element()
                                        }
                                        _ => div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Click any step in the vertical pipeline to choose its saved preset and path overrides.")
                                            .into_any_element(),
                                    }),
                            )
                            // Live Flow Output Console
                            .child(
                                section_card(cx)
                                    .flex_1()
                                    .min_h_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(section_title("Flow Execution Log", cx))
                                            .child(
                                                Button::new("fl-clear-log")
                                                    .label("Clear")
                                                    .ghost()
                                                    .xsmall()
                                                    .disabled(self.logs.is_empty())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.logs.clear();
                                                        cx.notify();
                                                    })),
                                            ),
                                    )
                                    .child(log_console(
                                        "fl-log-scroll",
                                        &self.logs,
                                        "Configure steps on the left and press Run Flow to execute the full pipeline.",
                                        cx,
                                    )),
                            ),
                    ),
            )
            .when_some(self.feedback.clone(), |el, (msg, is_err)| {
                el.child(feedback_banner(&msg, is_err, cx))
            })
    }
}

impl FlowPanel {
    fn render_step_inspector(
        &self,
        idx: usize,
        step: &FlowStep,
        cfg: &AppConfig,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut container = div().flex().flex_col().gap_2().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field_label("Step Title:", cx))
                .child(div().flex_1().child(Input::new(&self.step_label_input).small())),
        );

        match &step.kind {
            FlowStepKind::CreateProject {
                template_name,
                configure_blend,
                generate_default_texture,
                ..
            } => {
                let tpl_names: Vec<String> =
                    cfg.templates.iter().map(|t| t.name.clone()).collect();
                container = container
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Folder Template:", cx))
                            .children(tpl_names.into_iter().enumerate().map(|(i, tn)| {
                                let act = template_name.eq_ignore_ascii_case(&tn);
                                let b = Button::new(("fl-tpl", i))
                                    .label(tn.clone())
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::CreateProject {
                                                template_name, ..
                                            } = &mut s.kind
                                        {
                                            *template_name = tn.clone();
                                        }
                                        cx.notify();
                                    }));
                                if act { b.primary() } else { b.outline() }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Project Name:", cx))
                            .child(div().w(px(170.)).child(Input::new(&self.override_a_input).small()))
                            .child(field_label("Parent Dir:", cx))
                            .child(div().flex_1().child(Input::new(&self.override_b_input).small()))
                            .child(
                                Button::new("fl-pick-parent")
                                    .label("Browse")
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let inp = this.override_b_input.clone();
                                        this.pick_path_for_input(
                                            inp,
                                            false,
                                            true,
                                            "Choose Parent Folder for Project",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(
                                Checkbox::new("fl-cfg-blend")
                                    .label("Create configured .blend (Blender CLI)")
                                    .checked(*configure_blend)
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::CreateProject {
                                                configure_blend, ..
                                            } = &mut s.kind
                                        {
                                            *configure_blend = *checked;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("fl-gen-tex")
                                    .label("Generate starter texture")
                                    .checked(*generate_default_texture)
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::CreateProject {
                                                generate_default_texture,
                                                ..
                                            } = &mut s.kind
                                        {
                                            *generate_default_texture = *checked;
                                        }
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            FlowStepKind::RenderScene {
                renderer,
                flag_preset_name,
                skip_verified,
                ..
            } => {
                let presets: Vec<String> = cfg
                    .render_flag_presets
                    .iter()
                    .filter(|p| p.renderer == *renderer)
                    .map(|p| p.name.clone())
                    .collect();
                let current_renderer = *renderer;
                let flow_entity = cx.entity().downgrade();
                container = container
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Renderer:", cx))
                            .child(
                                Button::new("fl-renderer-menu")
                                    .label(format!("{} ▾", current_renderer.label()))
                                    .outline()
                                    .small()
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopLeft,
                                        move |mut menu, _, _| {
                                            menu = menu.label("CLI Renderer");
                                            for r in RendererKind::ALL {
                                                let weak = flow_entity.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(r.label())
                                                        .checked(current_renderer == r)
                                                        .on_click(move |_, _, cx| {
                                                            let _ = weak.update(cx, |this, cx| {
                                                                if let Some(s) = this
                                                                    .active_workflow
                                                                    .steps
                                                                    .get_mut(idx)
                                                                    && let FlowStepKind::RenderScene {
                                                                        renderer,
                                                                        ..
                                                                    } = &mut s.kind
                                                                {
                                                                    *renderer = r;
                                                                }
                                                                cx.notify();
                                                            });
                                                        }),
                                                );
                                            }
                                            menu
                                        },
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Flag Preset:", cx))
                            .children(presets.into_iter().enumerate().map(|(i, pn)| {
                                let act = flag_preset_name.eq_ignore_ascii_case(&pn);
                                let b = Button::new(("fl-rfp", i))
                                    .label(pn.clone())
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::RenderScene {
                                                flag_preset_name, ..
                                            } = &mut s.kind
                                        {
                                            *flag_preset_name = pn.clone();
                                        }
                                        cx.notify();
                                    }));
                                if act { b.primary() } else { b.outline() }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Scene:", cx))
                            .child(div().flex_1().child(Input::new(&self.override_a_input).small()))
                            .child(
                                Button::new("fl-pick-scene")
                                    .label("Browse")
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let inp = this.override_a_input.clone();
                                        this.pick_path_for_input(
                                            inp,
                                            true,
                                            false,
                                            "Choose Scene File to Render",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(field_label("Out Dir:", cx))
                            .child(div().w(px(160.)).child(Input::new(&self.override_b_input).small()))
                            .child(
                                Button::new("fl-pick-rout")
                                    .label("Dir")
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let inp = this.override_b_input.clone();
                                        this.pick_path_for_input(
                                            inp,
                                            false,
                                            true,
                                            "Choose Render Output Folder",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Start Frame:", cx))
                            .child(div().w(px(64.)).child(Input::new(&self.override_c_input).small()))
                            .child(field_label("End Frame:", cx))
                            .child(div().w(px(64.)).child(Input::new(&self.override_d_input).small()))
                            .child(
                                Checkbox::new("fl-skip-ver")
                                    .label("Skip verified frames")
                                    .checked(*skip_verified)
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::RenderScene {
                                                skip_verified, ..
                                            } = &mut s.kind
                                        {
                                            *skip_verified = *checked;
                                        }
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            FlowStepKind::HealthCheck {
                preset_name,
                fail_on_issues,
                ..
            } => {
                let presets: Vec<String> = cfg
                    .presets
                    .health_check
                    .iter()
                    .map(|p| p.name.clone())
                    .collect();
                container = container
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Health Preset:", cx))
                            .children(presets.into_iter().enumerate().map(|(i, pn)| {
                                let act = preset_name.eq_ignore_ascii_case(&pn);
                                let b = Button::new(("fl-hcp", i))
                                    .label(pn.clone())
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::HealthCheck {
                                                preset_name, ..
                                            } = &mut s.kind
                                        {
                                            *preset_name = pn.clone();
                                        }
                                        cx.notify();
                                    }));
                                if act { b.primary() } else { b.outline() }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Folder Override (blank = chained):", cx))
                            .child(div().flex_1().child(Input::new(&self.override_a_input).small()))
                            .child(
                                Button::new("fl-pick-hcdir")
                                    .label("Browse")
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let inp = this.override_a_input.clone();
                                        this.pick_path_for_input(
                                            inp,
                                            false,
                                            true,
                                            "Choose Sequence Folder Override",
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Checkbox::new("fl-hc-fail")
                                    .label("Halt Flow on issues")
                                    .checked(*fail_on_issues)
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::HealthCheck {
                                                fail_on_issues, ..
                                            } = &mut s.kind
                                        {
                                            *fail_on_issues = *checked;
                                        }
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            FlowStepKind::TranscodeMedia { preset_name, .. } => {
                let presets: Vec<String> = cfg
                    .presets
                    .transcoder
                    .iter()
                    .map(|p| p.name.clone())
                    .collect();
                container = container
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Transcoder Preset:", cx))
                            .children(presets.into_iter().enumerate().map(|(i, pn)| {
                                let act = preset_name.eq_ignore_ascii_case(&pn);
                                let b = Button::new(("fl-tcp", i))
                                    .label(pn.clone())
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::TranscodeMedia {
                                                preset_name, ..
                                            } = &mut s.kind
                                        {
                                            *preset_name = pn.clone();
                                        }
                                        cx.notify();
                                    }));
                                if act { b.primary() } else { b.outline() }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Input Override:", cx))
                            .child(div().flex_1().child(Input::new(&self.override_a_input).small()))
                            .child(field_label("Output Dir:", cx))
                            .child(div().flex_1().child(Input::new(&self.override_b_input).small()))
                            .child(
                                Button::new("fl-pick-tcout")
                                    .label("Out Dir")
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let inp = this.override_b_input.clone();
                                        this.pick_path_for_input(
                                            inp,
                                            false,
                                            true,
                                            "Choose Transcode Output Folder",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    );
            }
            FlowStepKind::RenameSequence { preset_name, .. } => {
                let presets: Vec<String> = cfg
                    .presets
                    .renamer
                    .iter()
                    .map(|p| p.name.clone())
                    .collect();
                container = container
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Renamer Preset:", cx))
                            .children(presets.into_iter().enumerate().map(|(i, pn)| {
                                let act = preset_name.eq_ignore_ascii_case(&pn);
                                let b = Button::new(("fl-rnp", i))
                                    .label(pn.clone())
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::RenameSequence {
                                                preset_name, ..
                                            } = &mut s.kind
                                        {
                                            *preset_name = pn.clone();
                                        }
                                        cx.notify();
                                    }));
                                if act { b.primary() } else { b.outline() }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Folder Override (blank = chained):", cx))
                            .child(div().flex_1().child(Input::new(&self.override_a_input).small())),
                    );
            }
            FlowStepKind::SyncFolder { preset_name, .. } => {
                let presets: Vec<String> = cfg.presets.sync.iter().map(|p| p.name.clone()).collect();
                container = container
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Sync Preset:", cx))
                            .children(presets.into_iter().enumerate().map(|(i, pn)| {
                                let act = preset_name.eq_ignore_ascii_case(&pn);
                                let b = Button::new(("fl-syp", i))
                                    .label(pn.clone())
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::SyncFolder {
                                                preset_name, ..
                                            } = &mut s.kind
                                        {
                                            *preset_name = pn.clone();
                                        }
                                        cx.notify();
                                    }));
                                if act { b.primary() } else { b.outline() }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Source (blank=chained):", cx))
                            .child(div().flex_1().child(Input::new(&self.override_a_input).small()))
                            .child(field_label("Target (e.g. Dropbox):", cx))
                            .child(div().flex_1().child(Input::new(&self.override_b_input).small()))
                            .child(
                                Button::new("fl-pick-stgt")
                                    .label("Browse")
                                    .outline()
                                    .xsmall()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let inp = this.override_b_input.clone();
                                        this.pick_path_for_input(
                                            inp,
                                            false,
                                            true,
                                            "Choose Sync Destination Folder",
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Extra Mirrors (comma-separated):", cx))
                            .child(div().flex_1().child(Input::new(&self.override_c_input).small())),
                    );
            }
            FlowStepKind::ValidateDelivery { spec_name, .. } => {
                let specs = default_delivery_specs();
                container = container
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(field_label("Delivery Spec:", cx))
                            .children(specs.into_iter().enumerate().map(|(i, sp)| {
                                let act = spec_name.eq_ignore_ascii_case(&sp.name);
                                let sn = sp.name.clone();
                                let b = Button::new(("fl-dsp", i))
                                    .label(sp.name)
                                    .xsmall()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(s) = this.active_workflow.steps.get_mut(idx)
                                            && let FlowStepKind::ValidateDelivery {
                                                spec_name, ..
                                            } = &mut s.kind
                                        {
                                            *spec_name = sn.clone();
                                        }
                                        cx.notify();
                                    }));
                                if act { b.primary() } else { b.outline() }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(field_label("Video File Override (blank=chained):", cx))
                            .child(div().flex_1().child(Input::new(&self.override_a_input).small())),
                    );
            }
        }
        container
    }
}
