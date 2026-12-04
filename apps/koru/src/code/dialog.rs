// SPDX-License-Identifier: MPL-2.0

//! **New worktree** dialog and **Project Git Settings** dialog (TECHNICAL.final
//! C3, C5, C6, C7, C10, §5, §7, §9).
//!
//! Built from existing KoruUI primitives (`koru_ui::modal::draw`,
//! `scene::floating_panel`, `TextInput`, `draw_button_enabled`, `ActionButton`)
//! and wrapped in `inspect::scope` so F12 shows the dialog and every field.

use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::{inspect, scene, theme};
use koru_git::{is_valid_worktree_name, slugify_task};
use koru_session_protocol::{ProjectGitSettings, ProjectId};
use koru_ui::button::{self, ButtonRole, draw_button_enabled};
use koru_ui::text_input::{InputStyle, TextInput};
use vello::Scene;
use vello::kurbo::Affine;
use winit::keyboard::{Key, ModifiersState, NamedKey};

/// One selectable coding agent offered by the Code project / worktree / session forms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentOption {
    pub id: String,
    pub label: String,
    pub model: String,
    pub mode: String,
    pub ready: bool,
    pub reasoning: koru_ai_core::ReasoningChoice,
    pub fast: Option<bool>,
}

/// Action returned by [`NewWorktreeDialog`] on key or pointer input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewWorktreeAction {
    Keep,
    Cancel,
    Submit {
        project_id: ProjectId,
        name: String,
        base: String,
        task: Option<String>,
        agent: Option<AgentOption>,
        /// Client-minted chat id kept across retries of the same dialog (§7).
        chat_id: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FocusField {
    Task,
    Name,
    Base,
    Agent,
    Create,
    Cancel,
}

/// Modal form for creating a worktree under a Git project.
pub struct NewWorktreeDialog {
    pub project_id: ProjectId,
    pub project_name: String,
    pub ai_enabled: bool,
    pub task_input: TextInput,
    pub name_input: TextInput,
    name_edited_manually: bool,
    pub branches: Vec<String>,
    pub selected_branch: usize,
    pub agents: Vec<AgentOption>,
    pub selected_agent: usize,
    pub error: Option<String>,
    pub busy: bool,
    /// Minted once per dialog so retrying after a lost reply sends the same id (§7).
    pub chat_id: String,
    focus: FocusField,
    task_rect: Rect,
    name_rect: Rect,
    base_rect: Rect,
    agent_rect: Rect,
    create_rect: Rect,
    cancel_rect: Rect,
    hover: Option<FocusField>,
}

impl NewWorktreeDialog {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        engine: &mut TextEngine,
        project_id: ProjectId,
        project_name: String,
        ai_enabled: bool,
        branches: Vec<String>,
        default_base: Option<&str>,
        agents: Vec<AgentOption>,
        default_agent: Option<&str>,
    ) -> Self {
        let mut task_input = TextInput::new(engine, theme::role::row());
        let mut name_input = TextInput::new(engine, theme::role::row());
        task_input.set_text(engine, "");
        name_input.set_text(engine, "");

        let selected_branch = default_base
            .and_then(|b| branches.iter().position(|x| x == b))
            .unwrap_or(0);

        // C10: default to last agent used in that project, else first ready agent.
        let selected_agent = default_agent
            .and_then(|id| agents.iter().position(|a| a.id == id))
            .or_else(|| agents.iter().position(|a| a.ready))
            .unwrap_or(0);

        let initial_focus = if ai_enabled {
            FocusField::Task
        } else {
            FocusField::Name
        };

        Self {
            project_id,
            project_name,
            ai_enabled,
            task_input,
            name_input,
            name_edited_manually: false,
            branches,
            selected_branch,
            agents,
            selected_agent,
            error: None,
            busy: false,
            chat_id: uuid::Uuid::new_v4().to_string(),
            focus: initial_focus,
            task_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            name_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            base_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            agent_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            create_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            cancel_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            hover: None,
        }
    }

    pub fn set_error(&mut self, message: String) {
        self.busy = false;
        self.error = Some(message);
    }

    fn focus_order(&self) -> Vec<FocusField> {
        let mut order = Vec::new();
        if self.ai_enabled {
            order.push(FocusField::Task);
        }
        order.push(FocusField::Name);
        if !self.branches.is_empty() {
            order.push(FocusField::Base);
        }
        if self.ai_enabled && !self.agents.is_empty() {
            order.push(FocusField::Agent);
        }
        order.push(FocusField::Create);
        order.push(FocusField::Cancel);
        order
    }

    fn move_focus(&mut self, backward: bool) {
        let order = self.focus_order();
        if order.is_empty() {
            return;
        }
        let pos = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if backward {
            (pos + order.len() - 1) % order.len()
        } else {
            (pos + 1) % order.len()
        };
        self.focus = order[next];
    }

    fn try_submit(&mut self) -> NewWorktreeAction {
        if self.busy {
            return NewWorktreeAction::Keep;
        }
        let name = self.name_input.raw_text().trim().to_owned();
        if !is_valid_worktree_name(&name) {
            self.error = Some(
                koru_i18n::code::t(crate::format::lang(), koru_i18n::code::Key::InvalidWorktreeName)
                    .to_owned(),
            );
            return NewWorktreeAction::Keep;
        }
        let base = self
            .branches
            .get(self.selected_branch)
            .cloned()
            .unwrap_or_else(|| "HEAD".to_owned());
        let task = if self.ai_enabled {
            let t = self.task_input.raw_text().trim().to_owned();
            if t.is_empty() { None } else { Some(t) }
        } else {
            None
        };
        let agent = if self.ai_enabled {
            self.agents.get(self.selected_agent).cloned()
        } else {
            None
        };
        if task.is_some()
            && let Some(ref a) = agent
            && !a.ready
        {
            self.error = Some(
                koru_i18n::code::t(crate::format::lang(), koru_i18n::code::Key::AgentNotReady).to_owned(),
            );
            return NewWorktreeAction::Keep;
        }
        self.error = None;
        self.busy = true;
        NewWorktreeAction::Submit {
            project_id: self.project_id,
            name,
            base,
            task,
            agent,
            chat_id: self.chat_id.clone(),
        }
    }

    pub fn key(
        &mut self,
        engine: &mut TextEngine,
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> NewWorktreeAction {
        if matches!(key, Key::Named(NamedKey::Escape)) {
            return NewWorktreeAction::Cancel;
        }
        if matches!(key, Key::Named(NamedKey::Tab)) {
            self.move_focus(mods.shift_key());
            return NewWorktreeAction::Keep;
        }
        if matches!(key, Key::Named(NamedKey::Enter)) {
            if self.focus == FocusField::Cancel {
                return NewWorktreeAction::Cancel;
            }
            return self.try_submit();
        }
        match self.focus {
            FocusField::Task => {
                let before = self.task_input.raw_text().to_owned();
                self.task_input.key(engine, key, text, mods);
                let after = self.task_input.raw_text().to_owned();
                if after != before && !self.name_edited_manually {
                    let slug = if after.trim().is_empty() {
                        String::new()
                    } else {
                        slugify_task(&after)
                    };
                    self.name_input.set_text(engine, &slug);
                }
            }
            FocusField::Name => {
                let before = self.name_input.raw_text().to_owned();
                self.name_input.key(engine, key, text, mods);
                if self.name_input.raw_text() != before {
                    self.name_edited_manually = !self.name_input.raw_text().trim().is_empty();
                }
            }
            FocusField::Base => {
                if matches!(key, Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown | NamedKey::Space))
                    && !self.branches.is_empty()
                {
                    self.selected_branch = (self.selected_branch + 1) % self.branches.len();
                } else if matches!(key, Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp))
                    && !self.branches.is_empty()
                {
                    self.selected_branch =
                        (self.selected_branch + self.branches.len() - 1) % self.branches.len();
                }
            }
            FocusField::Agent => {
                if matches!(key, Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown | NamedKey::Space))
                    && !self.agents.is_empty()
                {
                    self.selected_agent = (self.selected_agent + 1) % self.agents.len();
                } else if matches!(key, Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp))
                    && !self.agents.is_empty()
                {
                    self.selected_agent =
                        (self.selected_agent + self.agents.len() - 1) % self.agents.len();
                }
            }
            FocusField::Create if matches!(key, Key::Named(NamedKey::Space)) => {
                return self.try_submit();
            }
            FocusField::Cancel if matches!(key, Key::Named(NamedKey::Space)) => {
                return NewWorktreeAction::Cancel;
            }
            _ => {}
        }
        NewWorktreeAction::Keep
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        let next = if self.create_rect.contains(x, y) {
            Some(FocusField::Create)
        } else if self.cancel_rect.contains(x, y) {
            Some(FocusField::Cancel)
        } else if self.base_rect.contains(x, y) {
            Some(FocusField::Base)
        } else if self.agent_rect.contains(x, y) {
            Some(FocusField::Agent)
        } else if self.task_rect.contains(x, y) {
            Some(FocusField::Task)
        } else if self.name_rect.contains(x, y) {
            Some(FocusField::Name)
        } else {
            None
        };
        let changed = self.hover != next;
        self.hover = next;
        changed
    }

    pub fn pointer_press(&mut self, x: f32, y: f32, viewport: (f32, f32)) -> NewWorktreeAction {
        let panel = self.panel_rect(viewport);
        if !panel.contains(x, y) {
            return NewWorktreeAction::Cancel;
        }
        if self.cancel_rect.contains(x, y) {
            return NewWorktreeAction::Cancel;
        }
        if self.create_rect.contains(x, y) {
            return self.try_submit();
        }
        if self.task_rect.contains(x, y) {
            self.focus = FocusField::Task;
        } else if self.name_rect.contains(x, y) {
            self.focus = FocusField::Name;
        } else if self.base_rect.contains(x, y) && !self.branches.is_empty() {
            self.focus = FocusField::Base;
            self.selected_branch = (self.selected_branch + 1) % self.branches.len();
        } else if self.agent_rect.contains(x, y) && !self.agents.is_empty() {
            self.focus = FocusField::Agent;
            self.selected_agent = (self.selected_agent + 1) % self.agents.len();
        }
        NewWorktreeAction::Keep
    }

    fn panel_rect(&self, viewport: (f32, f32)) -> Rect {
        let w = 460.0_f32.min((viewport.0 - 32.0).max(280.0));
        let mut h = 230.0_f32;
        if self.ai_enabled {
            h += 126.0;
        }
        if self.error.is_some() {
            h += 32.0;
        }
        let h = h.min((viewport.1 - 32.0).max(200.0));
        Rect::new(
            ((viewport.0 - w) * 0.5).max(16.0),
            ((viewport.1 - h) * 0.5).max(16.0),
            w,
            h,
        )
    }

    pub fn draw(
        &mut self,
        scene_out: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        viewport: (f32, f32),
    ) {
        let panel = self.panel_rect(viewport);
        let p = theme::p();
        let lang = crate::format::lang();

        koru_ui::modal::draw(scene_out, root, viewport, |scene_out| {
            let _scope = inspect::scope(
                "NewWorktreeDialog",
                "component",
                root,
                scene::rect(panel.x, panel.y, panel.w, panel.h),
                |r| {
                    r.property("project", &self.project_name, "target project");
                    r.property("ai_enabled", self.ai_enabled, "C3");
                },
            );
            scene::floating_panel(
                scene_out,
                root,
                panel.x,
                panel.y,
                panel.w,
                panel.h,
                &scene::Panel::popover(10.0),
            );

            let pad = 20.0_f32;
            let mut y = panel.y + pad;
            let inner_w = panel.w - pad * 2.0;

            let title = format!(
                "{} — {}",
                koru_i18n::code::t(lang, koru_i18n::code::Key::NewWorktree),
                self.project_name
            );
            let title_l = engine.simple_layout(&title, theme::role::title());
            scene::draw_layout(scene_out, root, &title_l, panel.x + pad, y, Some(p.text));
            y += title_l.height() + 14.0;

            if self.ai_enabled {
                let lbl = engine.simple_layout(
                    koru_i18n::code::t(lang, koru_i18n::code::Key::TaskFieldLabel),
                    theme::role::meta(),
                );
                scene::draw_layout(scene_out, root, &lbl, panel.x + pad, y, Some(p.text_dim));
                y += lbl.height() + 4.0;
                self.task_rect = Rect::new(panel.x + pad, y, inner_w, 32.0);
                let focused = self.focus == FocusField::Task;
                self.task_input.draw(
                    scene_out,
                    root,
                    engine,
                    self.task_rect,
                    InputStyle::form(focused),
                    Some(koru_i18n::code::t(lang, koru_i18n::code::Key::TaskPlaceholder)),
                    focused,
                );
                y += 42.0;
            } else {
                self.task_rect = Rect::new(0.0, 0.0, 0.0, 0.0);
            }

            let name_lbl = engine.simple_layout(
                koru_i18n::code::t(lang, koru_i18n::code::Key::WorktreeNameLabel),
                theme::role::meta(),
            );
            scene::draw_layout(scene_out, root, &name_lbl, panel.x + pad, y, Some(p.text_dim));
            y += name_lbl.height() + 4.0;
            self.name_rect = Rect::new(panel.x + pad, y, inner_w, 32.0);
            let name_focused = self.focus == FocusField::Name;
            self.name_input.draw(
                scene_out,
                root,
                engine,
                self.name_rect,
                InputStyle::form(name_focused),
                Some("fix-the-rail-highlight"),
                name_focused,
            );
            y += 42.0;

            // Base branch picker row
            let base_lbl = engine.simple_layout(
                koru_i18n::code::t(lang, koru_i18n::code::Key::BaseBranchLabel),
                theme::role::meta(),
            );
            scene::draw_layout(scene_out, root, &base_lbl, panel.x + pad, y, Some(p.text_dim));
            y += base_lbl.height() + 4.0;
            self.base_rect = Rect::new(panel.x + pad, y, inner_w, 30.0);
            let base_val = self
                .branches
                .get(self.selected_branch)
                .map(String::as_str)
                .unwrap_or("HEAD");
            draw_picker_row(
                scene_out,
                root,
                engine,
                self.base_rect,
                base_val,
                self.hover == Some(FocusField::Base),
                self.focus == FocusField::Base,
            );
            y += 40.0;

            // Agent picker row (when Koru AI is on)
            if self.ai_enabled {
                let agent_lbl = engine.simple_layout(
                    koru_i18n::code::t(lang, koru_i18n::code::Key::AgentLabel),
                    theme::role::meta(),
                );
                scene::draw_layout(
                    scene_out,
                    root,
                    &agent_lbl,
                    panel.x + pad,
                    y,
                    Some(p.text_dim),
                );
                y += agent_lbl.height() + 4.0;
                self.agent_rect = Rect::new(panel.x + pad, y, inner_w, 30.0);
                let agent_val = self.agents.get(self.selected_agent).map_or_else(
                    || koru_i18n::code::t(lang, koru_i18n::code::Key::NoAgentsAvailable).to_owned(),
                    |a| {
                        if a.ready {
                            format!("{} · {}", a.label, a.model)
                        } else {
                            format!(
                                "{} ({})",
                                a.label,
                                koru_i18n::code::t(lang, koru_i18n::code::Key::AgentNotReady)
                            )
                        }
                    },
                );
                draw_picker_row(
                    scene_out,
                    root,
                    engine,
                    self.agent_rect,
                    &agent_val,
                    self.hover == Some(FocusField::Agent),
                    self.focus == FocusField::Agent,
                );
                y += 40.0;
            } else {
                self.agent_rect = Rect::new(0.0, 0.0, 0.0, 0.0);
            }

            if let Some(err) = &self.error {
                let err_l = engine.simple_layout(err, theme::role::meta());
                scene::draw_layout(
                    scene_out,
                    root,
                    &err_l,
                    panel.x + pad,
                    y,
                    Some(p.close_hover),
                );
            }

            // Bottom buttons: [Cancel] [Create]
            let btn_y = panel.y + panel.h - pad - button::H;
            let create_w = button::MIN_W.max(108.0);
            let cancel_w = button::MIN_W;
            self.create_rect = Rect::new(panel.x + panel.w - pad - create_w, btn_y, create_w, button::H);
            self.cancel_rect = Rect::new(
                self.create_rect.x - button::GAP - cancel_w,
                btn_y,
                cancel_w,
                button::H,
            );
            draw_button_enabled(
                scene_out,
                root,
                engine,
                self.cancel_rect,
                koru_i18n::code::t(lang, koru_i18n::code::Key::Cancel),
                ButtonRole::Secondary,
                self.hover == Some(FocusField::Cancel),
                self.focus == FocusField::Cancel,
                !self.busy,
            );
            draw_button_enabled(
                scene_out,
                root,
                engine,
                self.create_rect,
                if self.busy {
                    koru_i18n::code::t(lang, koru_i18n::code::Key::Creating)
                } else {
                    koru_i18n::code::t(lang, koru_i18n::code::Key::CreateAction)
                },
                ButtonRole::Primary,
                self.hover == Some(FocusField::Create),
                self.focus == FocusField::Create,
                !self.busy,
            );
        });
    }
}

/// Action returned by [`ProjectGitSettingsDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectGitSettingsAction {
    Keep,
    Cancel,
    Save {
        project_id: ProjectId,
        settings: ProjectGitSettings,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsField {
    Folder,
    Setup,
    Prefix,
    Save,
    Cancel,
}

/// Modal form for per-project `koru.*` Git config settings (C5, C6, C7).
pub struct ProjectGitSettingsDialog {
    pub project_id: ProjectId,
    pub project_name: String,
    pub folder_input: TextInput,
    pub setup_input: TextInput,
    pub prefix_input: TextInput,
    pub existing_agent: Option<String>,
    focus: SettingsField,
    folder_rect: Rect,
    setup_rect: Rect,
    prefix_rect: Rect,
    save_rect: Rect,
    cancel_rect: Rect,
    hover: Option<SettingsField>,
}

impl ProjectGitSettingsDialog {
    pub fn open(
        engine: &mut TextEngine,
        project_id: ProjectId,
        project_name: String,
        settings: &ProjectGitSettings,
    ) -> Self {
        let mut folder_input = TextInput::new(engine, theme::role::row());
        folder_input.set_text(engine, settings.worktree_folder.as_deref().unwrap_or(""));
        let mut setup_input = TextInput::new(engine, theme::role::row());
        setup_input.set_text(engine, settings.setup.as_deref().unwrap_or(""));
        let mut prefix_input = TextInput::new(engine, theme::role::row());
        prefix_input.set_text(engine, settings.branch_prefix.as_deref().unwrap_or(""));
        Self {
            project_id,
            project_name,
            folder_input,
            setup_input,
            prefix_input,
            existing_agent: settings.agent.clone(),
            focus: SettingsField::Setup,
            folder_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            setup_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            prefix_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            save_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            cancel_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            hover: None,
        }
    }

    fn build_save(&self) -> ProjectGitSettingsAction {
        let non_empty = |s: &str| {
            let t = s.trim();
            if t.is_empty() { None } else { Some(t.to_owned()) }
        };
        ProjectGitSettingsAction::Save {
            project_id: self.project_id,
            settings: ProjectGitSettings {
                worktree_folder: non_empty(self.folder_input.raw_text()),
                setup: non_empty(self.setup_input.raw_text()),
                agent: self.existing_agent.clone(),
                branch_prefix: non_empty(self.prefix_input.raw_text()),
            },
        }
    }

    pub fn key(
        &mut self,
        engine: &mut TextEngine,
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> ProjectGitSettingsAction {
        if matches!(key, Key::Named(NamedKey::Escape)) {
            return ProjectGitSettingsAction::Cancel;
        }
        if matches!(key, Key::Named(NamedKey::Tab)) {
            let order = [
                SettingsField::Folder,
                SettingsField::Setup,
                SettingsField::Prefix,
                SettingsField::Save,
                SettingsField::Cancel,
            ];
            let pos = order.iter().position(|f| *f == self.focus).unwrap_or(0);
            let next = if mods.shift_key() {
                (pos + order.len() - 1) % order.len()
            } else {
                (pos + 1) % order.len()
            };
            self.focus = order[next];
            return ProjectGitSettingsAction::Keep;
        }
        if matches!(key, Key::Named(NamedKey::Enter)) {
            if self.focus == SettingsField::Cancel {
                return ProjectGitSettingsAction::Cancel;
            }
            return self.build_save();
        }
        match self.focus {
            SettingsField::Folder => {
                self.folder_input.key(engine, key, text, mods);
            }
            SettingsField::Setup => {
                self.setup_input.key(engine, key, text, mods);
            }
            SettingsField::Prefix => {
                self.prefix_input.key(engine, key, text, mods);
            }
            _ => {}
        }
        ProjectGitSettingsAction::Keep
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        let next = if self.save_rect.contains(x, y) {
            Some(SettingsField::Save)
        } else if self.cancel_rect.contains(x, y) {
            Some(SettingsField::Cancel)
        } else if self.folder_rect.contains(x, y) {
            Some(SettingsField::Folder)
        } else if self.setup_rect.contains(x, y) {
            Some(SettingsField::Setup)
        } else if self.prefix_rect.contains(x, y) {
            Some(SettingsField::Prefix)
        } else {
            None
        };
        let changed = self.hover != next;
        self.hover = next;
        changed
    }

    pub fn pointer_press(&mut self, x: f32, y: f32, viewport: (f32, f32)) -> ProjectGitSettingsAction {
        let panel = self.panel_rect(viewport);
        if !panel.contains(x, y) || self.cancel_rect.contains(x, y) {
            return ProjectGitSettingsAction::Cancel;
        }
        if self.save_rect.contains(x, y) {
            return self.build_save();
        }
        if self.folder_rect.contains(x, y) {
            self.focus = SettingsField::Folder;
        } else if self.setup_rect.contains(x, y) {
            self.focus = SettingsField::Setup;
        } else if self.prefix_rect.contains(x, y) {
            self.focus = SettingsField::Prefix;
        }
        ProjectGitSettingsAction::Keep
    }

    fn panel_rect(&self, viewport: (f32, f32)) -> Rect {
        let w = 480.0_f32.min((viewport.0 - 32.0).max(280.0));
        let h = 340.0_f32.min((viewport.1 - 32.0).max(240.0));
        Rect::new(
            ((viewport.0 - w) * 0.5).max(16.0),
            ((viewport.1 - h) * 0.5).max(16.0),
            w,
            h,
        )
    }

    pub fn draw(
        &mut self,
        scene_out: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        viewport: (f32, f32),
    ) {
        let panel = self.panel_rect(viewport);
        let p = theme::p();
        let lang = crate::format::lang();

        koru_ui::modal::draw(scene_out, root, viewport, |scene_out| {
            let _scope = inspect::scope(
                "ProjectGitSettingsDialog",
                "component",
                root,
                scene::rect(panel.x, panel.y, panel.w, panel.h),
                |r| {
                    r.property("project", &self.project_name, "target project");
                },
            );
            scene::floating_panel(
                scene_out,
                root,
                panel.x,
                panel.y,
                panel.w,
                panel.h,
                &scene::Panel::popover(10.0),
            );

            let pad = 20.0_f32;
            let mut y = panel.y + pad;
            let inner_w = panel.w - pad * 2.0;

            let title = format!(
                "{} — {}",
                koru_i18n::code::t(lang, koru_i18n::code::Key::ProjectSettings),
                self.project_name
            );
            let tl = engine.simple_layout(&title, theme::role::title());
            scene::draw_layout(scene_out, root, &tl, panel.x + pad, y, Some(p.text));
            y += tl.height() + 14.0;

            let fl = engine.simple_layout(
                koru_i18n::code::t(lang, koru_i18n::code::Key::WorktreeFolderLabel),
                theme::role::meta(),
            );
            scene::draw_layout(scene_out, root, &fl, panel.x + pad, y, Some(p.text_dim));
            y += fl.height() + 4.0;
            self.folder_rect = Rect::new(panel.x + pad, y, inner_w, 32.0);
            let folder_focused = self.focus == SettingsField::Folder;
            self.folder_input.draw(
                scene_out,
                root,
                engine,
                self.folder_rect,
                InputStyle::form(folder_focused),
                Some(".wt"),
                folder_focused,
            );
            y += 42.0;

            let sl = engine.simple_layout(
                koru_i18n::code::t(lang, koru_i18n::code::Key::SetupCommandLabel),
                theme::role::meta(),
            );
            scene::draw_layout(scene_out, root, &sl, panel.x + pad, y, Some(p.text_dim));
            y += sl.height() + 4.0;
            self.setup_rect = Rect::new(panel.x + pad, y, inner_w, 32.0);
            let setup_focused = self.focus == SettingsField::Setup;
            self.setup_input.draw(
                scene_out,
                root,
                engine,
                self.setup_rect,
                InputStyle::form(setup_focused),
                Some("bash scripts/setup/worktree.sh"),
                setup_focused,
            );
            y += 36.0;
            // C7 PowerShell warning right under the setup command field.
            let warn = engine.simple_layout(
                koru_i18n::code::t(lang, koru_i18n::code::Key::SetupFailFastHint),
                theme::role::meta(),
            );
            scene::draw_layout(scene_out, root, &warn, panel.x + pad, y, Some(p.text_dim));
            y += warn.height() + 12.0;

            let pl = engine.simple_layout(
                koru_i18n::code::t(lang, koru_i18n::code::Key::BranchPrefixLabel),
                theme::role::meta(),
            );
            scene::draw_layout(scene_out, root, &pl, panel.x + pad, y, Some(p.text_dim));
            y += pl.height() + 4.0;
            self.prefix_rect = Rect::new(panel.x + pad, y, inner_w, 32.0);
            let prefix_focused = self.focus == SettingsField::Prefix;
            self.prefix_input.draw(
                scene_out,
                root,
                engine,
                self.prefix_rect,
                InputStyle::form(prefix_focused),
                Some("feat/"),
                prefix_focused,
            );

            let btn_y = panel.y + panel.h - pad - button::H;
            let save_w = button::MIN_W.max(96.0);
            let cancel_w = button::MIN_W;
            self.save_rect = Rect::new(panel.x + panel.w - pad - save_w, btn_y, save_w, button::H);
            self.cancel_rect = Rect::new(
                self.save_rect.x - button::GAP - cancel_w,
                btn_y,
                cancel_w,
                button::H,
            );
            draw_button_enabled(
                scene_out,
                root,
                engine,
                self.cancel_rect,
                koru_i18n::code::t(lang, koru_i18n::code::Key::Cancel),
                ButtonRole::Secondary,
                self.hover == Some(SettingsField::Cancel),
                self.focus == SettingsField::Cancel,
                true,
            );
            draw_button_enabled(
                scene_out,
                root,
                engine,
                self.save_rect,
                koru_i18n::code::t(lang, koru_i18n::code::Key::SaveAction),
                ButtonRole::Primary,
                self.hover == Some(SettingsField::Save),
                self.focus == SettingsField::Save,
                true,
            );
        });
    }
}

fn draw_picker_row(
    scene_out: &mut Scene,
    root: Affine,
    engine: &mut TextEngine,
    rect: Rect,
    value: &str,
    hovered: bool,
    focused: bool,
) {
    let p = theme::p();
    let bg = if hovered { p.hover_tint } else { p.ground };
    let border = if focused { p.accent } else { p.control_border };
    let shape = scene::rrect(rect.x, rect.y, rect.w, rect.h, 6.0);
    scene::fill(scene_out, root, bg, &shape);
    scene::stroke(scene_out, root, border, 1.0, &shape);
    let layout = engine.simple_layout(value, theme::role::row());
    let ty = scene::centre_y_in(&layout, rect);
    scene::draw_layout(scene_out, root, &layout, rect.x + 10.0, ty, Some(p.text));
}
