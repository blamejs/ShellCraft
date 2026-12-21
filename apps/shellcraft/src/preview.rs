use std::sync::Arc;
use std::sync::mpsc::SyncSender;

use craft::egui::{self, Frame, Key, RichText, ScrollArea, Ui, vec2};
use craft::theme::{Mode, ModeChoice};
use craft::ui::runtime::{
    env::{Env, Label, RootEnv, Word},
    frame::{self, FrameInput},
};
use craft::ui::style::rgba_color;

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Screen {
    Terminal,
    Accounts,
    Hosts,
    Agent,
    Palette,
    Settings,
    Tools,
}

impl Screen {
    const NAVIGATION: [Self; 5] = [Self::Terminal, Self::Agent, Self::Accounts, Self::Hosts, Self::Settings];

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "terminal" => Some(Self::Terminal),
            "accounts" => Some(Self::Accounts),
            "hosts" => Some(Self::Hosts),
            "agent" => Some(Self::Agent),
            "palette" => Some(Self::Palette),
            "settings" => Some(Self::Settings),
            "tools" => Some(Self::Tools),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Terminal => "Terminal",
            Self::Accounts => "Accounts",
            Self::Hosts => "Hosts and lanes",
            Self::Agent => "Agent session",
            Self::Palette => "Command palette",
            Self::Settings => "Settings",
            Self::Tools => "Tools",
        }
    }
}

enum PaletteAction {
    Screen(Screen),
    Tab(usize),
}

pub struct Preview {
    screen: Screen,
    settings: &'static str,
    tab: usize,
    focus_screen: bool,
    root: RootEnv,
    applied_mode: Option<ModeChoice>,
    palette: bool,
    focus_palette: bool,
    palette_return_focus: Option<egui::Id>,
    filter: String,
    vault_filter: String,
    notifications: bool,
    show_tools_in_capture: bool,
    capture: Option<SyncSender<Arc<egui::ColorImage>>>,
    capture_frames: u8,
    logo: egui::TextureHandle,
}

const PROJECT: &str = "vectorcraft";
const OTHER_PROJECTS: [&str; 2] = ["craft-libs", "shellcraft"];
const TABS: [&str; 4] = ["cargo test (build host)", "vectorcraft-b: git", "Agent session", "craft-libs"];
const SETTINGS: [&str; 8] = ["General", "Appearance", "Keys and shortcuts", "Profiles", "Vault", "Accounts", "Hosts", "Privacy"];
const ACCOUNTS: [(&str, Option<f32>, &str); 5] = [
    ("Claude 1", Some(0.0), "0% left"),
    ("Claude 2", Some(0.62), "62% left"),
    ("Codex 1", Some(0.29), "29% left"),
    ("Codex 2", Some(0.88), "88% left"),
    ("Gemini 1", None, "No reading yet"),
];

fn text(words: &Env, key: &'static str) -> std::borrow::Cow<'static, str> {
    words.view().resolve(&Label::Word(Word::plain(key))).into()
}

fn action(ui: &mut Ui, words: &Env, label: &'static str, enabled: bool) -> bool {
    let response = ui.add_enabled(enabled, egui::Button::new(text(words, label)));
    if !enabled {
        response.on_disabled_hover_text(text(words, "Unavailable in this preview"));
        return false;
    }
    response.clicked()
}

fn actions(ui: &mut Ui, words: &Env, labels: &[&'static str]) {
    ui.horizontal_wrapped(|ui| {
        for &label in labels {
            let _ = action(ui, words, label, false);
        }
    });
}

fn meter(ui: &mut Ui, label: impl Into<egui::WidgetText>, value: f32) {
    let label = ui.label(label);
    ui.add(egui::ProgressBar::new(value)).labelled_by(label.id);
}

fn card(ui: &mut Ui, title: impl Into<RichText>, show: impl FnOnce(&mut Ui)) {
    let title = title.into();
    ui.push_id(title.text().to_owned(), |ui| {
        Frame::group(ui.style()).inner_margin(12).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.heading(title);
            ui.add_space(6.0);
            show(ui);
        });
    });
}

impl Preview {
    pub fn new(screen: Screen, capture: Option<SyncSender<Arc<egui::ColorImage>>>, logo: egui::TextureHandle) -> Self {
        Self {
            screen: if matches!(screen, Screen::Palette | Screen::Tools) { Screen::Terminal } else { screen },
            settings: "Vault",
            tab: if screen == Screen::Agent { 2 } else { 0 },
            focus_screen: false,
            root: RootEnv::new().mode(ModeChoice::Dark),
            applied_mode: None,
            palette: screen == Screen::Palette,
            focus_palette: screen == Screen::Palette,
            palette_return_focus: None,
            filter: if screen == Screen::Palette { "run".into() } else { String::new() },
            vault_filter: String::new(),
            notifications: false,
            show_tools_in_capture: screen == Screen::Tools,
            capture,
            capture_frames: 0,
            logo,
        }
    }

    fn select_tab(&mut self, index: usize) {
        self.tab = index;
        self.change_screen(if index == 2 { Screen::Agent } else { Screen::Terminal });
    }

    fn open_screen(&mut self, screen: Screen) {
        match screen {
            Screen::Agent => self.select_tab(2),
            Screen::Terminal if self.tab == 2 => self.select_tab(0),
            screen => self.change_screen(screen),
        }
    }

    fn change_screen(&mut self, screen: Screen) {
        self.focus_screen |= self.screen != screen;
        self.screen = screen;
    }

    fn open_palette(&mut self, ctx: &egui::Context, return_focus: Option<egui::Id>) {
        egui::Popup::close_all(ctx);
        self.palette = true;
        self.focus_palette = true;
        self.palette_return_focus = return_focus;
    }

    fn close_palette(&mut self, ctx: &egui::Context) {
        self.palette = false;
        if let Some(id) = self.palette_return_focus.take() {
            ctx.memory_mut(|memory| memory.request_focus(id));
        } else {
            self.focus_screen = true;
        }
    }

    fn theme_button(&mut self, ui: &mut Ui, words: &Env) {
        let light = self.root.mode == ModeChoice::Light;
        if action(ui, words, if light { "Dark theme" } else { "Light theme" }, true) {
            self.root.mode = if light { ModeChoice::Dark } else { ModeChoice::Light };
            ui.ctx().request_repaint();
        }
    }

    fn chrome(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        ui.horizontal_wrapped(|ui| {
            ui.image((self.logo.id(), vec2(24.0, 24.0)));
            ui.heading(text(words, "ShellCraft"));
            ui.menu_button(PROJECT, |ui| {
                if ui.selectable_label(true, PROJECT).clicked() {
                    ui.close();
                }
                actions(ui, words, &OTHER_PROJECTS);
                let _ = action(ui, words, "Add project", false);
            });
            let tools = ui.button(text(words, "Tools"));
            let menu = egui::Popup::menu(&tools);
            let menu = if self.show_tools_in_capture { menu.open(true) } else { menu };
            menu.show(|ui| {
                for screen in Screen::NAVIGATION {
                    if action(ui, words, screen.label(), true) {
                        self.open_screen(screen);
                        ui.close();
                    }
                }
                for (label, page) in [("Vault", "Vault"), ("Project profiles", "Profiles")] {
                    if action(ui, words, label, true) {
                        self.settings = page;
                        self.open_screen(Screen::Settings);
                        ui.close();
                    }
                }
                if action(ui, words, "Command palette", true) {
                    self.open_palette(ui.ctx(), Some(tools.id));
                    ui.close();
                }
                ui.separator();
                for label in [
                    "New terminal",
                    "New agent tab",
                    "Connect to host",
                    "Split right",
                    "Split down",
                    "Find in terminal",
                    "Command history",
                    "Session journal",
                ] {
                    let _ = action(ui, words, label, false);
                }
            });
            ui.add_space(8.0);
            let search = ui.button(text(words, "Search commands"));
            if search.clicked() {
                self.open_palette(ui.ctx(), Some(search.id));
            }
            ui.weak(if cfg!(target_os = "macos") { "⌘ K" } else { "Ctrl+K" });
            if action(ui, words, "Claude 2 · 62% left", true) {
                self.open_screen(Screen::Accounts);
            }
            if action(ui, words, "Build host", true) {
                self.open_screen(Screen::Hosts);
            }
            if action(ui, words, "Settings", true) {
                self.open_screen(Screen::Settings);
            }
            if action(ui, words, "Notifications", true) {
                self.notifications = true;
            }
            self.theme_button(ui, words);
        });
        ui.horizontal_wrapped(|ui| {
            for screen in Screen::NAVIGATION {
                let response = ui.selectable_label(self.screen == screen, text(words, screen.label()));
                if response.clicked() {
                    self.open_screen(screen);
                }
                if self.focus_screen && self.screen == screen {
                    response.request_focus();
                    self.focus_screen = false;
                }
            }
        });
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        ScrollArea::vertical().show(ui, |ui| {
            ui.heading(text(words, "Projects"));
            ui.strong(PROJECT);
            for name in OTHER_PROJECTS {
                let _ = action(ui, words, name, false);
            }
            let _ = action(ui, words, "Add project", false);
            ui.separator();
            ui.heading(text(words, "Sessions"));
            for (index, label) in TABS.iter().enumerate() {
                if ui.selectable_label(self.tab == index, text(words, label)).clicked() {
                    self.select_tab(index);
                }
            }
            ui.separator();
            ui.heading(text(words, "Hosts"));
            for name in ["cargo-build", "mac", "mac2", "windows", "windows3"] {
                if ui.button(name).clicked() {
                    self.open_screen(Screen::Hosts);
                }
            }
            ui.separator();
            ui.heading(text(words, "Accounts"));
            for (name, value, label) in ACCOUNTS {
                if ui.button(name).clicked() {
                    self.open_screen(Screen::Accounts);
                }
                if let Some(value) = value {
                    meter(ui, text(words, label), value);
                } else {
                    ui.weak(text(words, label));
                }
            }
        });
    }

    fn terminal(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        ui.horizontal_wrapped(|ui| {
            for (index, label) in TABS.iter().enumerate() {
                if ui.selectable_label(self.tab == index, text(words, label)).clicked() {
                    self.select_tab(index);
                }
            }
        });
        actions(ui, words, &["New tab", "Close tab", "Split right", "Split down"]);
        ui.separator();
        let terminal = ui.visuals().code_bg_color;
        ui.columns(2, |panes| {
            for (index, pane) in panes.iter_mut().enumerate() {
                let (host, path, sample) = match (index, self.tab) {
                    (0, 0) => ("cargo-build", "~/lanes/vc-4412", "$ cargo test -p vectorcraft-engine\n\n   Compiling vectorcraft-geom\n   Compiling vectorcraft-text\n    Building [=================>       ] 412/538\n\n     Running tests/import_fuzz.rs\ntest svg_nested_use_depth ... ok"),
                    (0, 1) => ("mac", "~/src/vectorcraft-b", "$ git status --short --branch\n## fix/issue-4412\n M crates/engine/src/import/svg.rs"),
                    (0, 3) => ("mac", "~/src/craft-libs", "$ cargo check --workspace\n\n    Checking craft-ui\n    Finished dev profile"),
                    _ => ("mac", "~/src/vectorcraft", "$ git status\n\nOn branch main\nYour branch is up to date with 'upstream/main'.\n\nChanges not staged for commit:\n    modified: crates/engine/src/import/svg.rs\n    modified: crates/ui-egui/src/panels/layers.rs"),
                };
                Frame::group(pane.style()).fill(terminal).inner_margin(12).show(pane, |ui| {
                    ui.set_min_size(vec2(ui.available_width(), (ui.available_height() - 8.0).max(180.0)));
                    ui.horizontal_wrapped(|ui| { ui.strong(host); ui.monospace(path); });
                    actions(ui, words, &["Stop", "Split", "Pane options"]);
                    ui.separator();
                    ScrollArea::vertical().id_salt((self.tab, index)).show(ui, |ui| ui.monospace(sample));
                });
            }
        });
    }

    fn accounts(&self, ui: &mut Ui) {
        let words = &Env::of(ui);
        ui.heading(text(words, "Accounts and usage"));
        actions(ui, words, &["Add account", "Add provider", "Refresh"]);
        ui.columns(2, |cols| {
            let [left, right] = cols else { return };
            for (provider, choices, entries) in
                [("Anthropic", "In order", &ACCOUNTS[..2]), ("OpenAI", "Balanced", &ACCOUNTS[2..4]), ("Google", "First account only", &ACCOUNTS[4..])]
            {
                card(left, provider, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(text(words, "Rotation"));
                        ui.add_enabled_ui(false, |ui| {
                            egui::ComboBox::from_id_salt(provider).selected_text(text(words, choices)).show_ui(ui, |ui| {
                                for label in ["In order", "Balanced", "First account only"] {
                                    ui.label(text(words, label));
                                }
                            });
                        });
                    });
                    for &(name, value, label) in entries {
                        ui.push_id(name, |ui| {
                            ui.strong(name);
                            if let Some(value) = value {
                                meter(ui, format!("{} · {}", text(words, "5-hour limit"), text(words, label)), value);
                                meter(ui, format!("{} · {}", text(words, "Weekly limit"), text(words, "59% left")), 0.59);
                            } else {
                                ui.weak(text(words, label));
                            }
                            actions(ui, words, &["Account options", "Open session"]);
                        });
                    }
                });
            }
            card(right, text(words, "Upcoming resets"), |ui| {
                ui.label("19:00 · Claude 1, Claude 2");
                ui.label(format!("{} 03:00 · Codex 2", text(words, "Sunday")));
                ui.label(format!("{} 09:00 · {}", text(words, "Tuesday"), text(words, "Weekly reset")));
            });
            card(right, text(words, "Project pins"), |ui| {
                for project in [PROJECT, OTHER_PROJECTS[0], OTHER_PROJECTS[1]] {
                    ui.label(project);
                }
                actions(ui, words, &["Default account", "Fallback order", "Pin account"]);
            });
            card(right, text(words, "Sessions by account"), |ui| {
                ui.label("Claude 2 · vectorcraft");
                ui.label("Codex 2 · craft-libs");
                actions(ui, words, &["Open"]);
            });
        });
    }

    fn hosts(&self, ui: &mut Ui) {
        let words = &Env::of(ui);
        ui.heading(text(words, "Hosts and lanes"));
        card(ui, "cargo-build", |ui| {
            ui.weak(text(words, "Shared build host"));
            ui.columns(4, |cols| {
                for (col, (label, amount, value)) in cols.iter_mut().zip([
                    ("Load", "11.2 / 16", 0.70),
                    ("Memory", "45.1 / 62.8 GiB", 0.72),
                    ("Swap", "1.2 / 8.0 GiB", 0.15),
                    ("Disk", "812 / 1024 GiB", 0.79),
                ]) {
                    let metric = col.strong(text(words, label));
                    col.label(amount);
                    col.add(egui::ProgressBar::new(value)).labelled_by(metric.id);
                }
            });
            actions(ui, words, &["Show processes", "Refresh", "Add host"]);
        });
        ui.columns(2, |cols| {
            let [left, right] = cols else { return };
            card(left, text(words, "Cargo jobs by lane folder"), |ui| {
                for (folder, machine, job) in [
                    ("~/lanes/vc-4412", "mac", "cargo test"),
                    ("~/lanes/vc-4398", "mac2", "cargo clippy"),
                    ("~/lanes/cl-4401", "windows", "cargo xtask ci"),
                    ("~/lanes/sc-12", "mac", "cargo check --workspace"),
                ] {
                    ui.monospace(format!("{folder}  ·  {machine}  ·  {job}"));
                }
                actions(ui, words, &["Stop job", "Remove folders"]);
            });
            card(right, text(words, "Machines"), |ui| {
                for (name, label) in [("mac", "This device"), ("mac2", "Online"), ("windows", "Online"), ("windows3", "Offline")] {
                    ui.horizontal(|ui| {
                        ui.strong(name);
                        ui.label(text(words, label));
                    });
                }
                actions(ui, words, &["Open lane", "Claim lane", "Release claim"]);
            });
        });
    }

    fn agent(&self, ui: &mut Ui) {
        let words = &Env::of(ui);
        ui.heading(text(words, "Agent session"));
        ui.label("Claude 2 · ~/src/vectorcraft-b · fix/issue-4412");
        actions(ui, words, &["Hand off", "Session options"]);
        ui.columns(2, |cols| {
            let [left, right] = cols else { return };
            card(left, text(words, "Conversation"), |ui| {
                ui.label(text(words, "Fix the SVG import so nested use elements keep their transform."));
                ui.label(text(words, "The importer drops the transform on the second level of use."));
                ui.monospace("cargo test -p vectorcraft-engine svg_nested_use");
                actions(ui, words, &["View output", "View diff", "Account details", "Keep on Claude 2"]);
                ui.separator();
                ui.strong(text(words, "Approve this command?"));
                ui.monospace("git push -u origin fix/issue-4412");
                actions(ui, words, &["Approve once", "Always for this project", "Deny"]);
                let mut sample = String::new();
                ui.add_enabled(false, egui::TextEdit::multiline(&mut sample).hint_text(text(words, "Message the agent")));
                actions(ui, words, &["Attach", "Send"]);
            });
            card(right, text(words, "This session"), |ui| {
                ui.label("Claude 2");
                meter(ui, text(words, "62% left"), 0.62);
                ui.label(text(words, "Rules in force"));
                ui.monospace("AGENTS.md · CLAUDE.md · project profile");
                ui.label(text(words, "Recent commands"));
                ui.monospace("cargo test -p vectorcraft-engine");
            });
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        ui.horizontal_wrapped(|ui| {
            for page in SETTINGS {
                if ui.selectable_label(self.settings == page, text(words, page)).clicked() {
                    self.settings = page;
                }
            }
        });
        ui.separator();
        ui.heading(text(words, self.settings));
        match self.settings {
            "Vault" => self.vault(ui),
            "Profiles" => project_profile(ui, words),
            "Appearance" => {
                self.theme_button(ui, words);
                actions(ui, words, &["Interface font", "Terminal font", "Font size"]);
            }
            "Keys and shortcuts" => actions(ui, words, &["Search shortcuts", "Edit shortcut", "Reset shortcuts"]),
            "Accounts" => self.accounts(ui),
            "Hosts" => self.hosts(ui),
            "Privacy" => actions(ui, words, &["Clear session history", "Export local data", "Diagnostic reports"]),
            _ => actions(ui, words, &["Default shell", "Default working folder", "Restore tabs on launch"]),
        }
    }

    fn vault(&mut self, ui: &mut Ui) {
        let words = &Env::of(ui);
        ui.columns(2, |cols| {
            let [left, right] = cols else { return };
            card(left, text(words, "Sync"), |ui| actions(ui, words, &["Lock now", "Sync now", "Recovery key"]));
            card(left, text(words, "Items"), |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.vault_filter).hint_text(text(words, "Filter items")));
                actions(ui, words, &["All", "SSH hosts", "Keys", "API keys"]);
                let query = self.vault_filter.to_ascii_lowercase();
                for name in ["cargo-build", "build-host", "build-host-monitor", "github-deploy", "Anthropic API", "OpenAI API", "Gemini API"] {
                    if name.to_ascii_lowercase().contains(&query) {
                        ui.label(name);
                    }
                }
                actions(ui, words, &["Show value", "Copy value", "Add item"]);
            });
            card(left, text(words, "Devices"), |ui| {
                ui.label("mac · mac2 · windows · windows3");
                actions(ui, words, &["Remove device", "Enroll a device"]);
            });
            project_profile(right, words);
            card(right, text(words, "Synced with each device"), |ui| {
                ui.label(text(words, "Login sessions"));
                ui.label(text(words, "Project memory"));
            });
        });
    }

    fn command_palette(&mut self, ctx: &egui::Context) {
        let words = &Env::of_root(ctx);
        let mut selection = None;
        let screen = ctx.content_rect().size();
        let dialog = egui::Modal::new(egui::Id::unique("command-palette")).show(ctx, |ui| {
            ui.set_width(580.0_f32.min((screen.x - 24.0).max(0.0)));
            ui.horizontal_wrapped(|ui| {
                ui.heading(text(words, "Command palette"));
                if ui.button(text(words, "Close")).clicked() {
                    ui.close();
                }
            });
            let field = egui::TextEdit::singleline(&mut self.filter).desired_width(f32::INFINITY).hint_text(text(words, "Search commands"));
            let input = ui.add(field);
            if self.focus_palette {
                input.request_focus();
                self.focus_palette = false;
            }
            ui.separator();
            ScrollArea::vertical().max_height(screen.y * 0.65).show(ui, |ui| {
                let query = self.filter.to_ascii_lowercase();
                for (label, command) in [
                    ("Run on build host: tests of changed crates", None),
                    ("Run on build host: clippy on changed crates", None),
                    ("Run on build host: cargo xtask ci", None),
                    ("Run on build host: fmt check", None),
                    ("New agent tab with project account", None),
                    ("Switch to cargo test (build host)", Some(PaletteAction::Tab(0))),
                    ("Switch to agent session", Some(PaletteAction::Tab(2))),
                    ("Remove host folders of ended run", None),
                    ("Split pane right", None),
                    ("Split pane down", None),
                    ("Open settings", Some(PaletteAction::Screen(Screen::Settings))),
                    ("Open accounts", Some(PaletteAction::Screen(Screen::Accounts))),
                    ("Open hosts and lanes", Some(PaletteAction::Screen(Screen::Hosts))),
                ] {
                    if label.to_ascii_lowercase().contains(&query) && action(ui, words, label, command.is_some()) {
                        selection = command;
                    }
                }
            });
        });
        if dialog.should_close() || selection.is_some() {
            self.close_palette(ctx);
        }
        match selection {
            Some(PaletteAction::Screen(screen)) => self.open_screen(screen),
            Some(PaletteAction::Tab(index)) => self.select_tab(index),
            None => {}
        }
    }
}

fn project_profile(ui: &mut Ui, words: &Env) {
    card(ui, text(words, "Project profile"), |ui| {
        ui.strong(PROJECT);
        ui.label(text(words, "Rules files"));
        ui.monospace("AGENTS.md · CLAUDE.md · project profile");
        actions(ui, words, &["Add rules file", "Remove rules file"]);
        ui.label(text(words, "Environment"));
        ui.monospace("CRAFT_FONTS_DIR = ../craft-fonts\nCARGO_BUILD_JOBS = 4\nRUST_BACKTRACE = 1");
        actions(ui, words, &["Add variable", "Default host", "Default account", "Fallback order", "Save profile", "Discard"]);
    });
}

impl eframe::App for Preview {
    fn raw_input_hook(&mut self, ctx: &egui::Context, _: &mut egui::RawInput) {
        let _ = frame::take_output(ctx);
        frame::set_input(ctx, FrameInput::new(self.root.clone()));
        if self.applied_mode == Some(self.root.mode) {
            return;
        }
        let Some(definition) = craft::theme::builtins().iter().find(|definition| &definition.id == self.root.theme_id()) else {
            return;
        };
        let appearance = self.root.appearance(ctx);
        let colors = craft::theme::resolve_sized(definition, appearance, None, &self.root.sizes).tokens.color;
        let theme = if appearance.mode == Mode::Light { egui::Theme::Light } else { egui::Theme::Dark };
        ctx.set_theme(theme);
        ctx.style_mut_of(theme, |style| {
            let visuals = &mut style.visuals;
            visuals.panel_fill = rgba_color(colors.surface.panel);
            visuals.window_fill = rgba_color(colors.surface.raised);
            visuals.extreme_bg_color = rgba_color(colors.surface.sunken);
            visuals.code_bg_color = rgba_color(colors.surface.sunken);
            visuals.selection.bg_fill = rgba_color(colors.accent.strong);
            visuals.selection.stroke.color = rgba_color(colors.text.on_strong);
            visuals.hyperlink_color = rgba_color(colors.accent.text);
            visuals.window_stroke.color = rgba_color(colors.line.border);
            visuals.weak_text_color = Some(rgba_color(colors.text.muted));
            for (widgets, fill) in [
                (&mut visuals.widgets.noninteractive, colors.surface.background),
                (&mut visuals.widgets.inactive, colors.surface.control),
                (&mut visuals.widgets.hovered, colors.state.hover),
                (&mut visuals.widgets.active, colors.state.pressed),
                (&mut visuals.widgets.open, colors.state.selected),
            ] {
                widgets.bg_fill = rgba_color(fill);
                widgets.weak_bg_fill = rgba_color(fill);
                widgets.fg_stroke.color = rgba_color(colors.text.normal);
                widgets.bg_stroke.color = rgba_color(colors.line.border);
            }
        });
        self.applied_mode = Some(self.root.mode);
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, Key::K)) {
            if self.palette {
                self.close_palette(&ctx);
            } else {
                let return_focus = if egui::Popup::is_any_open(&ctx) { None } else { ctx.memory(|memory| memory.focused()) };
                self.open_palette(&ctx, return_focus);
            }
        }

        egui::Panel::top("chrome").show(ui, |ui| self.chrome(ui));
        egui::Panel::bottom("status").show(ui, |ui| {
            let words = &Env::of(ui);
            ui.horizontal_wrapped(|ui| {
                ui.strong(text(words, "UI preview"));
                ui.label(text(words, "Sample data"));
                ui.separator();
                let page = ui.label(text(words, self.screen.label()));
                ctx.accesskit_node_builder(page.id, |node| node.set_live(egui::accesskit::Live::Polite));
                ui.label(text(words, "Backends unavailable"));
            });
        });
        if matches!(self.screen, Screen::Terminal | Screen::Agent) {
            egui::Panel::left("projects").exact_size(248.0).show(ui, |ui| self.sidebar(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| match self.screen {
            Screen::Terminal => self.terminal(ui),
            screen => {
                ScrollArea::vertical()
                    .id_salt(screen.label())
                    .show(ui, |ui| match screen {
                        Screen::Accounts => self.accounts(ui),
                        Screen::Hosts => self.hosts(ui),
                        Screen::Agent => self.agent(ui),
                        Screen::Settings => self.settings(ui),
                        Screen::Terminal | Screen::Palette | Screen::Tools => {}
                    })
                    .inner
            }
        });

        if self.palette {
            self.command_palette(&ctx);
        }
        if self.notifications {
            let words = &Env::of_root(&ctx);
            egui::Window::new(text(words, "Notifications")).open(&mut self.notifications).show(&ctx, |ui| {
                ui.label(text(words, "No live notifications in this preview."));
            });
        }
        if self.focus_screen {
            ctx.request_repaint();
        }
        if self.capture.is_some() && self.capture_frames < 3 {
            ctx.request_repaint();
            self.capture_frames += 1;
        } else if let Some(send) = self.capture.take() {
            let close = ctx.clone();
            ctx.request_screenshot(move |image| {
                let _ = send.try_send(image);
                close.send_viewport_cmd(egui::ViewportCommand::Close);
            });
        }
    }
}
