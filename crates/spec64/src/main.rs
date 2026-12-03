//! Spec64 — system information, diagnostics and benchmarks for Windows (spec_scope.py).
//!
//! Classic system-information window: menu bar and toolbar on top, a category tree on
//! the left (Menu / Favorites tabs), a Field | Value view or a sortable table on the
//! right, and a live status bar (CPU / RAM / uptime).
//!
//! All state lives here; ui/app.slint only draws it (through the `Ui` global) and
//! reports gestures back. Slow work (WMI, benchmarks, service control) runs on worker
//! threads and comes back to the UI thread through [`work`].
//!
//! Developer switches: SPEC64_SELFTEST=1 opens every page and dialog,
//! SPEC64_SELFTEST_EXIT=1 closes the window afterwards, SPEC64_SCREENSHOT=path
//! saves a PNG of the window when the self-test (or the first data load) is done.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bench;
mod collect;
mod fmt;
mod live;
#[cfg(windows)]
mod mouse;
mod pages;
mod report;
mod val;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use scope_common::palette::{self, Neutrals};
use scope_common::services::{self, Service};
use scope_common::{i18n, settings as cfg, tr, win};

use collect::{Conn, Proc};
use live::Live;
use pages::{BenchEntry, FVal, Section, Spec, D};
use val::Get;

slint::include_modules!();

const APP_NAME: &str = "Spec64";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// The top tree node (all categories).
const ROOT: &str = "root";
const THEMES: [(&str, &str); 3] = [("system", "Follow system"), ("dark", "Dark"), ("light", "Light")];
const ACCENTS: [(&str, &str); 2] = [("color", "Colour"), ("mono", "Monochrome")];
const LANGS: [(&str, &str); 6] = [("auto", "System"), ("ru", "Русский"), ("uk", "Українська"), ("es", "Español"), ("zh", "中文"), ("en", "English")];
const MENUS: [&str; 7] = ["File", "Edit", "View", "Favorites", "Report", "Tools", "Help"];
const GRAPH_W: f64 = 600.0;
const GRAPH_H: f64 = 180.0;
const GRAPH_N: usize = 120;

// ---------------------------------------------------------------------------
//  Settings (%LOCALAPPDATA%\Spec64\settings.json)
// ---------------------------------------------------------------------------
#[derive(Clone, Debug, serde::Serialize)]
struct Settings {
    /// light | dark | system
    mode: String,
    /// auto | ru | en | ...
    language: String,
    /// page shown on start
    page: String,
    /// expanded tree categories
    open: Vec<String>,
    favorites: Vec<String>,
    statusbar: bool,
    /// color (blue / own colour) | mono (black / white)
    accent: String,
    /// "" (blue #4CC2FF) | "#RRGGBB" | "windows"
    accent_color: String,
    /// benchmark id -> last 10 results
    bench: BTreeMap<String, Vec<BenchEntry>>,
}

fn load_settings(path: &std::path::Path) -> (Settings, Option<cfg::Issue>) {
    let (m, issue) = cfg::read(path, false);
    let mut s = Settings {
        mode: cfg::take(&m, "mode", "dark".into()),
        language: cfg::take(&m, "language", "auto".into()),
        page: cfg::take(&m, "page", "summary".into()),
        open: cfg::take(&m, "open", vec!["computer".into()]),
        favorites: cfg::take(&m, "favorites", vec![]),
        statusbar: cfg::take(&m, "statusbar", true),
        accent: cfg::take(&m, "accent", "color".into()),
        accent_color: cfg::take(&m, "accent_color", String::new()),
        bench: cfg::take(&m, "bench", BTreeMap::new()),
    };
    if pages::node(&s.page).is_none() {
        s.page = "summary".into();
    }
    (s, issue)
}

// ---------------------------------------------------------------------------
//  State
// ---------------------------------------------------------------------------
/// The System Stability Test while its dialog is open.
struct Stab {
    stop: Option<Arc<AtomicBool>>,
    start: Option<Instant>,
    load: VecDeque<f64>,
    temp: VecDeque<Option<f64>>,
}

/// One step of a service action (run off the UI thread; the first failure ends the chain).
#[derive(Clone)]
enum Step {
    Sc(&'static str, String),
    Backup(String),
    Stop(String),
    DeleteFile(String),
}

#[derive(Clone)]
enum SvcAct {
    Stop,
    Start,
    Open,
    Delete,
    DeleteFile,
    DeleteBoth,
    Close,
}

type Action = Box<dyn FnOnce(&Ctx)>;

struct State {
    settings: Settings,
    settings_path: PathBuf,
    admin: bool,
    // ---- data
    data: Map<String, Value>,
    services: Vec<Service>,
    diskhealth: Option<Map<String, Value>>,
    processes: Option<Vec<Proc>>,
    connections: Option<Vec<Conn>>,
    zones: Option<Vec<(String, f64)>>,
    live: Option<Live>,
    // ---- view
    page: String,
    back: Vec<String>,
    fwd: Vec<String>,
    loading: bool,
    tab: String,
    open: BTreeSet<String>,
    filter: String,
    filter_focus: bool,
    /// page -> (column, ascending)
    sort: HashMap<String, (usize, bool)>,
    spec: Option<Spec>,
    /// Field rows: (section title, label) per row, None for section headers.
    field_keys: Vec<Option<(String, String)>>,
    fields: Rc<VecModel<FieldRow>>,
    /// Table rows shown (indices into the spec's rows, filtered and sorted).
    shown: Vec<usize>,
    rows: Rc<VecModel<TableRow>>,
    selected: Option<usize>,
    sel_text: Option<String>,
    status: String,
    errors: HashMap<String, String>,
    need_loading: HashSet<String>,
    // ---- work
    bench_running: Option<String>,
    bench_queue: VecDeque<String>,
    stab: Option<Stab>,
    thermal_wanted: Arc<AtomicBool>,
    // ---- popups
    menu: Option<usize>,
    confirm: Option<Action>,
    svc_actions: Vec<SvcAct>,
    svc: Option<Service>,
    toast_gen: u64,
    toast_path: Option<String>,
    picker: scope_common::picker::Shared,
    picker_show: Option<scope_common::picker::Show>,
    /// The theme in use follows Windows: its last known darkness.
    system_dark: bool,
}

/// What every callback holds: the state and the window.
#[derive(Clone)]
struct Ctx {
    st: Rc<RefCell<State>>,
    app: slint::Weak<AppWindow>,
}

thread_local! {
    static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
}

/// Run `f` with the app context (UI thread only).
fn with_ctx(f: impl FnOnce(&Ctx)) {
    let ctx = CTX.with(|c| c.borrow().clone());
    if let Some(ctx) = ctx {
        f(&ctx);
    }
}

/// `job` on a worker thread, then `done(ctx, result)` on the UI thread.
fn work<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&Ctx, T) + Send + 'static) {
    scope_common::spawn(job, move |r| with_ctx(|c| done(c, r)));
}

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn title_of(pid: &str) -> String {
    if pid == ROOT {
        return APP_NAME.into();
    }
    pages::node(pid).map(|n| tr!(n.title)).unwrap_or_else(|| pid.to_string())
}

fn icon_of(pid: &str) -> &'static str {
    pages::node(pid).map(|n| n.icon).unwrap_or("home")
}

fn parent_of(pid: &str) -> Option<&'static str> {
    pages::node(pid).and_then(|n| n.parent)
}

fn children_of(pid: &str) -> Vec<&'static str> {
    if pid == ROOT {
        return pages::nodes().iter().filter(|n| n.parent.is_none()).map(|n| n.id).collect();
    }
    pages::node(pid).map(|n| n.children.clone()).unwrap_or_default()
}

fn is_leaf(pid: &str) -> bool {
    pages::node(pid).map(|n| n.children.is_empty()).unwrap_or(false)
}

/// The data key a page reads on demand is there.
fn need_ready(st: &State, pid: &str) -> bool {
    match pid {
        "physical" => st.diskhealth.is_some(),
        "processes" => st.processes.is_some(),
        "connections" => st.connections.is_some(),
        _ => true,
    }
}

fn d_of(st: &State) -> D<'_> {
    D {
        m: &st.data,
        admin: st.admin,
        live: st.live.as_ref(),
        zones: st.zones.as_deref(),
        diskhealth: st.diskhealth.as_ref(),
        processes: st.processes.as_deref().unwrap_or(&[]),
        connections: st.connections.as_deref().unwrap_or(&[]),
        services: &st.services,
        bench: &st.settings.bench,
        bench_running: st.bench_running.as_deref(),
    }
}

fn panic_text(e: Box<dyn std::any::Any + Send>) -> String {
    e.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| e.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}

/// Rows of a Field | Value page: section headers and items with something to show.
fn field_rows(sections: &[Section]) -> (Vec<FieldRow>, Vec<Option<(String, String)>>) {
    let mut rows = Vec::new();
    let mut keys = Vec::new();
    for sec in sections {
        let items = sec.visible();
        if items.is_empty() {
            continue;
        }
        rows.push(FieldRow { header: true, icon: ss(sec.icon), label: ss(&sec.title), ..Default::default() });
        keys.push(None);
        for (label, value) in items {
            rows.push(field_row(sec.icon, label, value));
            keys.push(Some((sec.title.clone(), label.to_string())));
        }
    }
    (rows, keys)
}

fn field_row(icon: &str, label: &str, value: &FVal) -> FieldRow {
    let (bar, frac) = match value {
        FVal::Bar(_, f) => (true, *f as f32),
        FVal::Text(_) => (false, 0.0),
    };
    let text = value.text();
    FieldRow {
        header: false,
        icon: ss(icon),
        label: ss(label),
        value: ss(text),
        bar,
        frac,
        selected: false,
        tip: if !bar && text.chars().count() > 70 { ss(text) } else { SharedString::new() },
    }
}

/// SVG path of one graph line (values 0..100 over the last GRAPH_N ticks).
fn graph_path(values: &VecDeque<Option<f64>>) -> String {
    let pts: Vec<(usize, f64)> = values.iter().enumerate().filter_map(|(i, v)| v.map(|v| (i, v))).collect();
    if pts.len() < 2 {
        return String::new();
    }
    let step = GRAPH_W / (GRAPH_N - 1) as f64;
    let off = GRAPH_N - values.len();
    let y = |v: f64| GRAPH_H - v.clamp(0.0, 100.0) / 100.0 * (GRAPH_H - 4.0) - 2.0;
    let mut out = String::new();
    for (n, (i, v)) in pts.iter().enumerate() {
        out.push_str(&format!("{} {:.1} {:.1} ", if n == 0 { 'M' } else { 'L' }, (i + off) as f64 * step, y(*v)));
    }
    out
}

impl Ctx {
    fn app(&self) -> AppWindow {
        self.app.upgrade().expect("window is gone")
    }

    fn save_settings(&self) {
        let st = self.st.borrow();
        let value = serde_json::to_value(&st.settings).unwrap_or_default();
        cfg::save(&st.settings_path, &value);
    }

    // ---- theme ----------------------------------------------------------
    fn apply_theme(&self) {
        let (accent, accent_color, mode) = {
            let st = self.st.borrow();
            (st.settings.accent.clone(), st.settings.accent_color.clone(), st.settings.mode.clone())
        };
        let pal = palette::palette_for(&accent, &accent_color, Neutrals::Scope);
        let dark = palette::mode_is_dark(&mode);
        self.st.borrow_mut().system_dark = palette::system_dark();
        let colors = palette::theme_colors(&pal, Neutrals::Scope, dark);
        let app = self.app();
        scope_common::apply_theme_colors!(app.global::<Theme>(), &colors);
    }

    fn set_mode(&self, mode: &str) {
        self.st.borrow_mut().settings.mode = mode.into();
        self.save_settings();
        self.apply_theme();
        self.render_chrome();
        self.render_settings();
    }

    fn set_accent(&self, accent: &str) {
        self.st.borrow_mut().settings.accent = accent.into();
        self.save_settings();
        self.apply_theme();
        self.render_chrome();
        self.render_settings();
    }

    /// value: "" (the scheme's blue) | "#RRGGBB" | "windows".
    fn set_accent_color(&self, value: &str) {
        self.st.borrow_mut().settings.accent_color = value.into();
        self.set_accent("color");
    }

    fn set_language(&self, code: &str) {
        self.st.borrow_mut().settings.language = code.into();
        self.save_settings();
        let lang = i18n::set_language(code, &win::ui_language());
        self.app().global::<T>().set_lang(ss(lang));
        self.render_all();
    }

    // ---- helpers --------------------------------------------------------
    fn toast(&self, msg: &str, ok: bool) {
        self.toast_with(msg, ok, None);
    }

    /// A floating note; `open` adds an "Open" action that opens that file.
    fn toast_with(&self, msg: &str, ok: bool, open: Option<String>) {
        let generation = {
            let mut st = self.st.borrow_mut();
            st.toast_gen += 1;
            st.toast_path = open.clone();
            st.toast_gen
        };
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_toast_text(ss(msg));
        ui.set_toast_ok(ok);
        ui.set_toast_action(if open.is_some() { ss(tr!("Open")) } else { SharedString::new() });
        ui.set_toast_shown(true);
        let ms = if ok { 4000 } else { 7000 };
        let me = self.clone();
        scope_common::after(ms, move || {
            if me.st.borrow().toast_gen == generation {
                me.app().global::<Ui>().set_toast_shown(false);
            }
        });
    }

    fn hide_toast(&self) {
        self.st.borrow_mut().toast_gen += 1;
        self.app().global::<Ui>().set_toast_shown(false);
    }

    fn set_status(&self, text: &str) {
        self.st.borrow_mut().status = text.into();
        let shown = if text.is_empty() { tr!("Ready") } else { text.to_string() };
        self.app().global::<Ui>().set_status_left(ss(shown));
    }

    fn safe_build(&self, pid: &str) -> Spec {
        let built = {
            let st = self.st.borrow();
            let d = d_of(&st);
            catch_unwind(AssertUnwindSafe(|| pages::build(pid, &d)))
        };
        match built {
            Ok(spec) => spec,
            Err(e) => {
                let msg = panic_text(e);
                eprintln!("[{APP_NAME}] page {pid} failed: {msg}");
                self.st.borrow_mut().errors.insert(pid.to_string(), msg.clone());
                Spec::Fields(vec![Section {
                    title: tr!("Error"),
                    icon: "error_outline",
                    items: vec![(tr!("This page could not be built"), Some(FVal::Text(msg)))],
                }])
            }
        }
    }

    fn open_dialog(&self, name: &str) {
        self.close_menu();
        self.app().global::<Ui>().set_dialog(ss(name));
    }

    fn close_dialog(&self) {
        let app = self.app();
        let ui = app.global::<Ui>();
        if ui.get_dialog() == "stability" {
            self.stab_stop();
            self.st.borrow_mut().stab = None;
            self.update_thermal_wanted();
        }
        self.st.borrow_mut().confirm = None;
        ui.set_dialog(SharedString::new());
        app.invoke_focus_keys();
    }

    fn confirm(&self, title: &str, message: &str, yes_label: &str, on_yes: Action) {
        self.st.borrow_mut().confirm = Some(on_yes);
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_dlg_title(ss(title));
        ui.set_dlg_text(ss(message));
        ui.set_confirm_yes(ss(yes_label));
        self.open_dialog("confirm");
    }

    fn confirm_yes(&self) {
        let action = self.st.borrow_mut().confirm.take();
        self.close_dialog();
        if let Some(action) = action {
            action(self);
        }
    }

    // ---- menu bar -------------------------------------------------------
    fn menu_entry(id: &str, text: String, icon: &str, shortcut: &str, enabled: bool) -> MenuEntry {
        MenuEntry { kind: 0, id: ss(id), text: ss(text), icon: ss(icon), shortcut: ss(shortcut), checked: -1, enabled }
    }

    fn check_entry(id: String, text: String, checked: bool) -> MenuEntry {
        MenuEntry { kind: 0, id: ss(id), text: ss(text), icon: SharedString::new(), shortcut: SharedString::new(), checked: checked as i32, enabled: true }
    }

    fn separator() -> MenuEntry {
        MenuEntry { kind: 1, enabled: true, checked: -1, ..Default::default() }
    }

    fn submenu_entry(id: &str, text: String) -> MenuEntry {
        MenuEntry { kind: 2, id: ss(id), text: ss(text), checked: -1, enabled: true, ..Default::default() }
    }

    fn menu_items(&self, index: usize) -> Vec<MenuEntry> {
        let st = self.st.borrow();
        let pid = st.page.as_str();
        let leaf = is_leaf(pid);
        let fav = st.settings.favorites.iter().any(|f| f == pid);
        let e = Self::menu_entry;
        match index {
            0 => {
                let mut v = vec![e("save_report", tr!("Save report…"), "save_alt", "Ctrl+S", true)];
                if !st.admin && cfg!(windows) {
                    v.push(e("restart_admin", tr!("Restart as administrator"), "shield", "", true));
                }
                v.push(Self::separator());
                v.push(e("exit", tr!("Exit"), "logout", "Alt+F4", true));
                v
            }
            1 => vec![
                e("copy", tr!("Copy"), "content_copy", "Ctrl+C", true),
                e("copy_page", tr!("Copy page"), "copy_all", "Ctrl+Shift+C", leaf),
                e("find", tr!("Find in page"), "search", "Ctrl+F", matches!(st.spec, Some(Spec::Table { .. }))),
            ],
            2 => vec![
                e("back", tr!("Back"), "arrow_back", "Alt+←", !st.back.is_empty()),
                e("forward", tr!("Forward"), "arrow_forward", "Alt+→", !st.fwd.is_empty()),
                e("refresh", tr!("Refresh"), "refresh", "F5", true),
                Self::separator(),
                Self::check_entry("statusbar".into(), tr!("Status bar"), st.settings.statusbar),
                Self::submenu_entry("theme", tr!("Theme")),
                Self::submenu_entry("accent", tr!("Accent colour")),
                Self::submenu_entry("language", tr!("Language")),
                Self::separator(),
                e("settings", tr!("Settings…"), "settings", "", true),
            ],
            3 => {
                let mut v = vec![e(
                    "favorite",
                    if fav { tr!("Remove from favorites") } else { tr!("Add to favorites") },
                    if fav { "star" } else { "star_border" },
                    "Ctrl+D",
                    leaf,
                )];
                let favs: Vec<&String> = st.settings.favorites.iter().filter(|f| pages::node(f).is_some()).collect();
                if !favs.is_empty() {
                    v.push(Self::separator());
                    for f in favs {
                        v.push(e(&format!("fav:{f}"), title_of(f), icon_of(f), "", true));
                    }
                }
                v
            }
            4 => vec![
                e("report", tr!("Report wizard…"), "description", "", true),
                e("quick_page", tr!("Quick report: current page (HTML)"), "", "", leaf),
                e("quick_full", tr!("Quick report: all pages (HTML)"), "", "", true),
            ],
            5 => vec![
                e("stability", tr!("System Stability Test"), "monitor_heart", "", true),
                e("bench_all", tr!("Run all benchmarks"), "speed", "", st.bench_running.is_none()),
            ],
            _ => vec![e("about", tr!("About {app}", app = APP_NAME), "info_outline", "", true)],
        }
    }

    fn submenu_items(&self, id: &str) -> Vec<MenuEntry> {
        let st = self.st.borrow();
        let s = &st.settings;
        match id {
            "theme" => THEMES.iter().map(|(m, l)| Self::check_entry(format!("mode:{m}"), tr!(l), s.mode == *m)).collect(),
            "accent" => {
                let mut v: Vec<MenuEntry> = ACCENTS.iter().map(|(a, l)| Self::check_entry(format!("accent:{a}"), tr!(l), s.accent == *a)).collect();
                v.push(Self::separator());
                v.push(Self::menu_entry("pick_color", tr!("Choose colour…"), "palette", "", true));
                v.push(Self::menu_entry("reset_color", tr!("Reset to the scheme colour"), "restart_alt", "", !s.accent_color.is_empty() && s.accent == "color"));
                v
            }
            "language" => LANGS
                .iter()
                .map(|(c, l)| Self::check_entry(format!("lang:{c}"), if *c == "auto" { tr!(l) } else { l.to_string() }, s.language == *c))
                .collect(),
            _ => vec![],
        }
    }

    fn open_menu(&self, index: usize, x: f32) {
        self.st.borrow_mut().menu = Some(index);
        let items = self.menu_items(index);
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_menu_index(index as i32);
        ui.set_menu_x(x);
        ui.set_menu_items(model(items));
        ui.set_sub_open(false);
        ui.set_menu_open(true);
    }

    fn close_menu(&self) {
        self.st.borrow_mut().menu = None;
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_menu_open(false);
        ui.set_sub_open(false);
        ui.set_menu_index(-1);
    }

    fn open_submenu(&self, id: &str, y: f32) {
        let app = self.app();
        let ui = app.global::<Ui>();
        if id.is_empty() {
            ui.set_sub_open(false);
            return;
        }
        ui.set_sub_items(model(self.submenu_items(id)));
        ui.set_sub_y(y);
        ui.set_sub_open(true);
    }

    fn menu_activate(&self, id: &str) {
        self.close_menu();
        match id {
            "save_report" | "report" => self.open_report(),
            "restart_admin" => self.restart_admin(),
            "exit" => self.exit_app(),
            "copy" => self.copy_selected(),
            "copy_page" => self.copy_page(),
            "find" => self.focus_filter(),
            "back" => self.go_back(),
            "forward" => self.go_forward(),
            "refresh" => self.refresh(),
            "statusbar" => self.toggle_statusbar(),
            "pick_color" => self.open_color_picker(),
            "reset_color" => self.set_accent_color(""),
            "settings" => self.open_settings(),
            "favorite" => self.toggle_favorite(),
            "quick_page" => self.save_report("page", "html", false),
            "quick_full" => self.save_report("full", "html", false),
            "stability" => self.open_stability(),
            "bench_all" => self.run_all_benchmarks(),
            "about" => self.open_about(),
            _ => {
                if let Some(m) = id.strip_prefix("mode:") {
                    self.set_mode(m);
                } else if let Some(a) = id.strip_prefix("accent:") {
                    self.set_accent(a);
                } else if let Some(c) = id.strip_prefix("lang:") {
                    self.set_language(c);
                } else if let Some(f) = id.strip_prefix("fav:") {
                    self.navigate(f, true);
                }
            }
        }
    }

    // ---- chrome: menu titles, toolbar, status bar -------------------------
    fn render_chrome(&self) {
        let app = self.app();
        let ui = app.global::<Ui>();
        let menu = {
            let st = self.st.borrow();
            let pid = st.page.as_str();
            ui.set_menus(model(MENUS.iter().map(|m| ss(tr!(m))).collect()));
            ui.set_can_back(!st.back.is_empty());
            ui.set_can_forward(!st.fwd.is_empty());
            ui.set_can_up(pid != ROOT);
            ui.set_loading(st.loading);
            ui.set_leaf(is_leaf(pid));
            ui.set_favorite(st.settings.favorites.iter().any(|f| f == pid));
            let mut crumbs = vec![APP_NAME.to_string()];
            if let Some(p) = parent_of(pid) {
                crumbs.push(title_of(p));
            }
            if pid != ROOT {
                crumbs.push(title_of(pid));
            }
            ui.set_crumbs(ss(crumbs.join("  ›  ")));
            ui.set_statusbar(st.settings.statusbar);
            st.menu
        };
        if let Some(i) = menu {
            ui.set_menu_items(model(self.menu_items(i)));
            ui.set_sub_open(false);
        }
    }

    fn render_status(&self) {
        let app = self.app();
        let ui = app.global::<Ui>();
        let st = self.st.borrow();
        ui.set_status_left(ss(if st.status.is_empty() { tr!("Ready") } else { st.status.clone() }));
        ui.set_admin(st.admin);
        ui.set_status_admin(ss(if st.admin { tr!("Administrator") } else { tr!("Limited mode — run as administrator for full information") }));
        let mut items = Vec::new();
        if let Some(s) = &st.live {
            items.push(format!("{} {:.0} %", tr!("CPU"), s.cpu_total));
            items.push(format!("{} {:.0} %", tr!("RAM"), s.mem.percent));
            items.push(format!("{} {}", tr!("Uptime"), fmt::fdur(Some(s.uptime)).unwrap_or_default()));
        }
        ui.set_status_right(ss(items.join("   ·   ")));
    }

    // ---- tree -----------------------------------------------------------
    fn render_tree(&self) {
        let st = self.st.borrow();
        let row = |pid: &str, depth: i32, expanded: i32| TreeRow {
            id: ss(pid),
            title: ss(title_of(pid)),
            icon: ss(icon_of(pid)),
            depth,
            expanded,
            selected: pid == st.page,
            root: pid == ROOT,
        };
        let mut rows = Vec::new();
        if st.tab == "menu" {
            rows.push(row(ROOT, 0, -1));
            for cat in pages::nodes().iter().filter(|n| n.parent.is_none()) {
                let is_open = st.open.contains(cat.id);
                rows.push(row(cat.id, 1, is_open as i32));
                if is_open {
                    rows.extend(cat.children.iter().map(|k| row(k, 2, -1)));
                }
            }
        } else {
            rows.extend(st.settings.favorites.iter().filter(|f| pages::node(f).is_some()).map(|f| row(f, 0, -1)));
        }
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_tab(ss(&st.tab));
        ui.set_tree(model(rows));
    }

    fn tree_toggle(&self, pid: &str) {
        {
            let mut st = self.st.borrow_mut();
            if !st.open.remove(pid) {
                st.open.insert(pid.to_string());
            }
            st.settings.open = st.open.iter().cloned().collect();
        }
        self.save_settings();
        self.render_tree();
    }

    fn tree_clicked(&self, pid: &str) {
        let closed_category = {
            let st = self.st.borrow();
            st.tab == "menu" && pid != ROOT && !is_leaf(pid) && !st.open.contains(pid)
        };
        if closed_category {
            let mut st = self.st.borrow_mut();
            st.open.insert(pid.to_string());
            st.settings.open = st.open.iter().cloned().collect();
        }
        self.navigate(pid, true);
    }

    // ---- selection / copy ----------------------------------------------
    fn select_field(&self, i: usize) {
        let text = {
            let st = self.st.borrow();
            let Some(Some((_, label))) = st.field_keys.get(i) else { return };
            let value = st.fields.row_data(i).map(|r| r.value.to_string()).unwrap_or_default();
            format!("{label}\t{value}")
        };
        self.select(i, text, true);
    }

    fn select_row(&self, i: usize) {
        let text = {
            let st = self.st.borrow();
            let Some(r) = st.rows.row_data(i) else { return };
            r.cells.iter().map(|c| c.to_string()).collect::<Vec<_>>().join("\t")
        };
        self.select(i, text, false);
    }

    fn select(&self, i: usize, text: String, field: bool) {
        let mut st = self.st.borrow_mut();
        let prev = st.selected.replace(i);
        st.sel_text = Some(text);
        if field {
            for (j, on) in [(prev, false), (Some(i), true)] {
                if let Some(j) = j
                    && let Some(mut r) = st.fields.row_data(j) {
                        r.selected = on;
                        st.fields.set_row_data(j, r);
                    }
            }
        } else {
            for (j, on) in [(prev, false), (Some(i), true)] {
                if let Some(j) = j
                    && let Some(mut r) = st.rows.row_data(j) {
                        r.selected = on;
                        st.rows.set_row_data(j, r);
                    }
            }
        }
    }

    fn set_clipboard(text: &str) -> bool {
        arboard::Clipboard::new().and_then(|mut c| c.set_text(text.to_string())).is_ok()
    }

    fn copy_selected(&self) {
        let text = self.st.borrow().sel_text.clone();
        if let Some(text) = text
            && Self::set_clipboard(&text) {
                let short: String = text.replace('\t', " — ").chars().take(80).collect();
                self.set_status(&tr!("Copied: {text}", text = short));
            }
    }

    fn copy_page(&self) {
        let text = {
            let st = self.st.borrow();
            st.spec.as_ref().map(|spec| report::spec_text(&title_of(&st.page), spec))
        };
        if let Some(text) = text
            && Self::set_clipboard(&text) {
                self.set_status(&tr!("Page copied to the clipboard"));
            }
    }

    fn focus_filter(&self) {
        if matches!(self.st.borrow().spec, Some(Spec::Table { .. })) {
            self.app().invoke_focus_filter();
        }
    }

    // ---- page header ----------------------------------------------------
    fn render_header(&self) {
        let st = self.st.borrow();
        let pid = st.page.as_str();
        let app = self.app();
        let ui = app.global::<Ui>();
        let mut kind = "";
        let mut sub = String::new();
        let (mut running, busy) = (false, st.bench_running.is_some());
        match &st.spec {
            Some(Spec::Table { rows, .. }) => {
                kind = "table";
                let (shown, total) = (st.shown.len(), rows.len());
                sub = if shown == total { tr!("{n} items", n = total) } else { tr!("{shown} of {n} items", shown = shown, n = total) };
            }
            Some(Spec::Bench { bench, .. }) => {
                kind = "bench";
                running = st.bench_running.as_deref() == Some(bench.as_str());
            }
            _ if pages::LIVE.contains(&pid) => kind = "live",
            _ => {}
        }
        ui.set_page_title(ss(title_of(pid)));
        ui.set_page_icon(ss(icon_of(pid)));
        ui.set_page_root(pid == ROOT);
        ui.set_page_sub(ss(sub));
        ui.set_header_kind(ss(kind));
        ui.set_bench_running(running);
        ui.set_bench_busy(busy);
        ui.set_loading(st.loading);
    }

    // ---- page body ------------------------------------------------------
    fn render_page(&self, keep_filter: bool) {
        let pid = {
            let mut st = self.st.borrow_mut();
            if !keep_filter {
                st.filter.clear();
            }
            st.filter_focus = false;
            st.selected = None;
            st.sel_text = None;
            st.field_keys.clear();
            st.shown.clear();
            st.spec = None;
            st.page.clone()
        };
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_filter(ss(&self.st.borrow().filter));
        let (category, loading, ready) = {
            let st = self.st.borrow();
            (!children_of(&pid).is_empty() || pid == ROOT, st.loading, need_ready(&st, &pid))
        };
        if category {
            let tiles: Vec<Tile> = children_of(&pid).iter().map(|k| Tile { id: ss(k), title: ss(title_of(k)), icon: ss(icon_of(k)) }).collect();
            ui.set_tiles(model(tiles));
            ui.set_body_kind("category".into());
        } else if loading {
            ui.set_loading_text(ss(tr!("Reading system information…")));
            ui.set_body_kind("loading".into());
        } else if !ready {
            ui.set_loading_text(ss(tr!("Reading…")));
            ui.set_body_kind("loading".into());
            if self.st.borrow_mut().need_loading.insert(pid.clone()) {
                self.load_need(&pid);
            }
        } else {
            let spec = self.safe_build(&pid);
            match &spec {
                Spec::Fields(sections) | Spec::Bench { sections, .. } => {
                    let (rows, keys) = field_rows(sections);
                    let mut st = self.st.borrow_mut();
                    st.field_keys = keys;
                    st.fields = Rc::new(VecModel::from(rows));
                    ui.set_fields(ModelRc::from(st.fields.clone()));
                    ui.set_body_kind("fields".into());
                }
                Spec::Table { columns, right, rows, services } => {
                    let fixed: u32 = columns.iter().map(|c| c.1).sum();
                    let sort = self.st.borrow().sort.get(&pid).copied();
                    let cols: Vec<Column> = columns
                        .iter()
                        .enumerate()
                        .map(|(i, (t, w))| Column {
                            title: ss(t),
                            width: *w as f32,
                            right: right.get(i).copied().unwrap_or(false),
                            arrow: match sort {
                                Some((c, asc)) if c == i => if asc { 1 } else { 2 },
                                _ => 0,
                            },
                        })
                        .collect();
                    ui.set_columns(model(cols));
                    ui.set_fixed_width(fixed as f32);
                    ui.set_table_empty(rows.is_empty());
                    let admin = self.st.borrow().admin;
                    let hint = if *services {
                        let mut h = tr!("Double-click a service to control it.");
                        if !admin {
                            h = format!("{h}  {}", tr!("Run as administrator to stop or delete services."));
                        }
                        h
                    } else {
                        String::new()
                    };
                    ui.set_table_hint(ss(hint));
                    ui.set_body_kind("table".into());
                }
            }
            self.st.borrow_mut().spec = Some(spec);
            if matches!(self.st.borrow().spec, Some(Spec::Table { .. })) {
                self.fill_table();
            }
        }
        if !matches!(self.st.borrow().spec, Some(Spec::Table { .. })) {
            app.invoke_focus_keys();
        }
        self.render_header();
    }

    /// Filtered and sorted rows of the table page.
    fn fill_table(&self) {
        let mut st = self.st.borrow_mut();
        let st = &mut *st;
        let Some(Spec::Table { rows, .. }) = &st.spec else { return };
        let q = st.filter.trim().to_lowercase();
        let mut shown: Vec<usize> = (0..rows.len()).filter(|&i| q.is_empty() || rows[i].cells.iter().any(|c| c.to_lowercase().contains(&q))).collect();
        if let Some(&(col, asc)) = st.sort.get(&st.page) {
            shown.sort_by(|&a, &b| {
                let o = rows[a].keys.get(col).partial_cmp(&rows[b].keys.get(col)).unwrap_or(std::cmp::Ordering::Equal);
                if asc { o } else { o.reverse() }
            });
        }
        let table: Vec<TableRow> = shown.iter().map(|&i| TableRow { cells: model(rows[i].cells.iter().map(ss).collect()), selected: false }).collect();
        st.shown = shown;
        st.selected = None;
        st.sel_text = None;
        st.rows = Rc::new(VecModel::from(table));
        self.app().global::<Ui>().set_rows(ModelRc::from(st.rows.clone()));
    }

    fn on_filter(&self, text: &str) {
        self.st.borrow_mut().filter = text.to_string();
        self.fill_table();
        self.render_header();
    }

    fn sort(&self, col: usize) {
        {
            let mut st = self.st.borrow_mut();
            if !matches!(st.spec, Some(Spec::Table { .. })) {
                return;
            }
            let pid = st.page.clone();
            let next = match st.sort.get(&pid) {
                Some(&(c, up)) if c == col => (col, !up),
                _ => (col, true),
            };
            st.sort.insert(pid, next);
        }
        self.render_page(true);
    }

    fn row_double_clicked(&self, i: usize) {
        let svc = {
            let st = self.st.borrow();
            match &st.spec {
                Some(Spec::Table { rows, services: true, .. }) => {
                    st.shown.get(i).and_then(|&r| rows[r].service).and_then(|s| st.services.get(s).cloned())
                }
                _ => None,
            }
        };
        if let Some(s) = svc {
            self.open_service(s);
        }
    }

    fn load_need(&self, pid: &str) {
        let pid = pid.to_string();
        enum Got {
            Health(Map<String, Value>),
            Procs(Vec<Proc>),
            Conns(Vec<Conn>),
        }
        let key = pid.clone();
        work(
            move || match key.as_str() {
                "physical" => Got::Health(collect::disk_health()),
                "processes" => Got::Procs(collect::processes()),
                _ => Got::Conns(collect::connections()),
            },
            move |c, got| {
                {
                    let mut st = c.st.borrow_mut();
                    match got {
                        Got::Health(h) => st.diskhealth = Some(h),
                        Got::Procs(p) => st.processes = Some(p),
                        Got::Conns(n) => st.connections = Some(n),
                    }
                    st.need_loading.remove(&pid);
                }
                if c.st.borrow().page == pid {
                    c.render_page(true);
                }
            },
        );
    }

    /// Sensor page: new values into the existing rows; rebuild when the shape changed.
    fn update_live(&self) {
        let (pid, loading) = {
            let st = self.st.borrow();
            (st.page.clone(), st.loading)
        };
        if loading || !pages::LIVE.contains(&pid.as_str()) {
            return;
        }
        let spec = self.safe_build(&pid);
        let Spec::Fields(sections) = &spec else { return };
        let (rows, keys) = field_rows(sections);
        let same = {
            let st = self.st.borrow();
            st.field_keys == keys && rows.iter().enumerate().all(|(i, r)| st.fields.row_data(i).map(|o| o.bar == r.bar).unwrap_or(false))
        };
        if !same {
            self.render_page(false);
            return;
        }
        let mut st = self.st.borrow_mut();
        for (i, mut r) in rows.into_iter().enumerate() {
            let Some(old) = st.fields.row_data(i) else { continue };
            r.selected = old.selected;
            if old != r {
                st.fields.set_row_data(i, r);
            }
        }
        st.spec = Some(spec);
    }

    // ---- navigation -----------------------------------------------------
    fn navigate(&self, pid: &str, push: bool) {
        if pid != ROOT && pages::node(pid).is_none() {
            return;
        }
        {
            let mut st = self.st.borrow_mut();
            if pid != st.page && push {
                let cur = st.page.clone();
                st.back.push(cur);
                st.fwd.clear();
            }
            st.page = pid.to_string();
            if let Some(p) = parent_of(pid) {
                st.open.insert(p.to_string());
            }
            if pid != ROOT {
                st.settings.page = pid.to_string();
                st.settings.open = st.open.iter().cloned().collect();
            }
        }
        if pid != ROOT {
            self.save_settings();
        }
        self.update_thermal_wanted();
        self.render_page(false);
        self.render_tree();
        self.render_chrome();
    }

    fn go_back(&self) {
        let target = {
            let mut st = self.st.borrow_mut();
            let Some(prev) = st.back.pop() else { return };
            let cur = st.page.clone();
            st.fwd.push(cur);
            prev
        };
        self.navigate(&target, false);
    }

    fn go_forward(&self) {
        let target = {
            let mut st = self.st.borrow_mut();
            let Some(next) = st.fwd.pop() else { return };
            let cur = st.page.clone();
            st.back.push(cur);
            next
        };
        self.navigate(&target, false);
    }

    fn go_up(&self) {
        let pid = self.st.borrow().page.clone();
        if pid != ROOT {
            self.navigate(parent_of(&pid).unwrap_or(ROOT), true);
        }
    }

    fn toggle_favorite(&self) {
        let added = {
            let mut st = self.st.borrow_mut();
            let pid = st.page.clone();
            if !is_leaf(&pid) {
                return;
            }
            let favs = &mut st.settings.favorites;
            if let Some(i) = favs.iter().position(|f| *f == pid) {
                favs.remove(i);
                false
            } else {
                favs.push(pid);
                true
            }
        };
        self.set_status(&if added { tr!("Added to favorites") } else { tr!("Removed from favorites") });
        self.save_settings();
        self.render_tree();
        self.render_chrome();
    }

    fn toggle_statusbar(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.settings.statusbar = !st.settings.statusbar;
        }
        self.save_settings();
        self.render_chrome();
    }

    fn exit_app(&self) {
        self.stab_stop();
        let _ = slint::quit_event_loop();
    }

    fn restart_admin(&self) {
        if win::restart_as_admin() {
            self.exit_app();
        }
    }

    // ---- data loading ---------------------------------------------------
    fn load_all(&self) {
        self.st.borrow_mut().loading = true;
        self.set_status(&tr!("Reading system information…"));
        self.render_chrome();
        self.render_header();
        let started = Instant::now();
        work(
            || {
                catch_unwind(|| {
                    let services = std::thread::spawn(services::load_services);
                    let data = collect::collect();
                    (data, services.join().unwrap_or_default())
                })
                .map_err(panic_text)
            },
            move |c, result| {
                c.st.borrow_mut().loading = false;
                match result {
                    Ok((data, services)) => {
                        {
                            let mut st = c.st.borrow_mut();
                            st.data = data;
                            st.services = services;
                            st.diskhealth = None;
                            st.processes = None;
                            st.connections = None;
                        }
                        let secs = format!("{:.1}", started.elapsed().as_secs_f64());
                        c.set_status(&tr!("Ready — data read in {s:.1f} s", s = secs));
                    }
                    Err(e) => {
                        c.set_status("");
                        c.toast(&tr!("Couldn't read the system information: {err}", err = e), false);
                    }
                }
                c.render_page(true);
                c.render_chrome();
            },
        );
    }

    fn refresh(&self) {
        if !self.st.borrow().loading {
            self.load_all();
        }
    }

    // ---- services -------------------------------------------------------
    fn reload_services(&self) {
        work(services::load_services, |c, list| {
            c.st.borrow_mut().services = list;
            if c.st.borrow().page == "services" {
                c.render_page(true);
            }
        });
    }

    fn run_step(step: &Step) -> (bool, String) {
        match step {
            Step::Sc(verb, name) => services::run_sc(&[verb, name]),
            Step::Backup(name) => services::backup_service(name, APP_NAME),
            Step::Stop(name) => services::stop_service(name, Duration::from_secs(20)),
            Step::DeleteFile(path) => services::delete_file(path),
        }
    }

    /// Confirm, run the steps off the UI thread (the first failure ends the chain),
    /// report, reload the list.
    fn service_action(&self, title: String, body: String, yes: String, steps: Vec<Step>, done_msg: String) {
        self.confirm(
            &title,
            &body,
            &yes,
            Box::new(move |c: &Ctx| {
                c.set_status(&tr!("Working…"));
                work(
                    move || {
                        let mut res = (true, String::new());
                        for step in &steps {
                            res = Ctx::run_step(step);
                            if !res.0 {
                                break; // never delete the file after a failed unregister
                            }
                        }
                        res
                    },
                    move |c, (ok, out)| {
                        c.set_status("");
                        c.toast(&if ok { done_msg } else { tr!("Failed: {err}", err = out) }, ok);
                        c.reload_services();
                    },
                );
            }),
        );
    }

    fn open_service(&self, s: Service) {
        let exe = services::exe_from_binpath(&s.binpath);
        let admin = self.st.borrow().admin;
        let dash = |v: &str| if v.is_empty() { "—".to_string() } else { v.to_string() };
        let info = vec![
            (tr!("Name"), s.name.clone(), false),
            (tr!("Status"), tr!(pages::map_name(pages::SERVICE_STATUS, &s.status)), false),
            (tr!("Startup"), tr!(pages::map_name(pages::SERVICE_START, &s.start)), false),
            (tr!("Account"), s.account.clone(), false),
            (tr!("Privilege"), tr!(&s.sec_label), false),
            (tr!("PID"), if s.pid != 0 { s.pid.to_string() } else { "—".into() }, false),
            (tr!("File"), dash(&exe), true),
            (tr!("Description"), dash(&s.description), false),
        ];
        let mut acts: Vec<(String, SvcAct, bool, bool)> = Vec::new(); // text, act, primary, danger
        if s.status == "running" {
            acts.push((tr!("Stop"), SvcAct::Stop, false, false));
        } else if s.status == "stopped" && s.start != "disabled" {
            acts.push((tr!("Start"), SvcAct::Start, false, false));
        }
        if !exe.is_empty() {
            acts.push((tr!("Open file location"), SvcAct::Open, false, false));
        }
        acts.push((tr!("Delete service"), SvcAct::Delete, false, true));
        if !exe.is_empty() && !services::protected_file(&exe) {
            // never svchost.exe & co.
            acts.push((tr!("Delete file"), SvcAct::DeleteFile, false, true));
            acts.push((tr!("Delete service + file"), SvcAct::DeleteBoth, false, true));
        }
        acts.push((tr!("Close"), SvcAct::Close, true, false));
        {
            let mut st = self.st.borrow_mut();
            st.svc_actions = acts.iter().map(|a| a.1.clone()).collect();
            st.svc = Some(s.clone());
        }
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_dlg_title(ss(&s.display));
        ui.set_info(model(info.into_iter().map(|(k, v, mono)| InfoRow { key: ss(k), value: ss(v), mono }).collect()));
        ui.set_actions(model(acts.into_iter().map(|(t, _, primary, danger)| DlgAction { text: ss(t), primary, danger, enabled: true }).collect()));
        ui.set_notice(ss(if admin { String::new() } else { tr!("Run as administrator to stop or delete services.") }));
        self.open_dialog("service");
    }

    fn service_dialog_action(&self, i: usize) {
        let (act, s) = {
            let st = self.st.borrow();
            (st.svc_actions.get(i).cloned(), st.svc.clone())
        };
        let (Some(act), Some(s)) = (act, s) else { return };
        self.close_dialog();
        let exe = services::exe_from_binpath(&s.binpath);
        let (name, display) = (s.name.clone(), s.display.clone());
        match act {
            SvcAct::Close => {}
            SvcAct::Open => {
                let (ok, out) = services::reveal_in_explorer(&exe);
                if !ok {
                    self.toast(&tr!("Couldn't open location: {err}", err = out), false);
                }
            }
            SvcAct::Start => self.service_action(
                tr!("Start service?"),
                tr!("“{name}” will be started.", name = display),
                tr!("Start"),
                vec![Step::Sc("start", name.clone())],
                tr!("Started {name}", name = name),
            ),
            SvcAct::Stop => self.service_action(
                tr!("Stop service?"),
                tr!("“{name}” will stop. Services that depend on it may stop too.", name = display),
                tr!("Stop"),
                vec![Step::Stop(name.clone())],
                tr!("Stopped {name}", name = name),
            ),
            SvcAct::Delete => self.service_action(
                tr!("Delete service?"),
                tr!("“{name}” will be unregistered. Its program file stays on disk. Its registry key is backed up first.", name = display),
                tr!("Delete"),
                vec![Step::Backup(name.clone()), Step::Stop(name.clone()), Step::Sc("delete", name.clone())],
                tr!("Service {name} deleted", name = name),
            ),
            SvcAct::DeleteFile => self.service_action(
                tr!("Delete file?"),
                tr!("{path}\n\nThe service stays registered. The file goes to the Recycle Bin.", path = exe),
                tr!("Delete"),
                vec![Step::DeleteFile(exe.clone())],
                tr!("File deleted"),
            ),
            SvcAct::DeleteBoth => self.service_action(
                tr!("Delete service and file?"),
                tr!("“{name}” will be unregistered (its registry key is backed up first) and its file moved to the Recycle Bin:\n{path}", name = display, path = exe),
                tr!("Delete both"),
                vec![Step::Backup(name.clone()), Step::Stop(name.clone()), Step::Sc("delete", name.clone()), Step::DeleteFile(exe.clone())],
                format!("{} · {}", tr!("Service {name} deleted", name = name), tr!("File deleted")),
            ),
        }
    }

    // ---- benchmarks -----------------------------------------------------
    fn run_bench(&self, bid: &str) {
        if self.st.borrow().bench_running.is_some() {
            return;
        }
        let name = tr!(pages::bench_name(bid));
        self.st.borrow_mut().bench_running = Some(bid.to_string());
        self.set_status(&tr!("Benchmark running: {name}…", name = name));
        self.after_bench_change(bid);
        let id = bid.to_string();
        work(
            move || catch_unwind(|| bench::run(&id)).map_err(panic_text).and_then(|r| r),
            {
                let bid = bid.to_string();
                move |c, result: Result<(f64, &'static str), String>| {
                    match result {
                        Ok((value, unit)) => {
                            let value: f64 = value;
                            {
                                let mut st = c.st.borrow_mut();
                                let hist = st.settings.bench.entry(bid.clone()).or_default();
                                hist.push(BenchEntry {
                                    date: chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
                                    value: (value * 1000.0).round() / 1000.0,
                                });
                                let extra = hist.len().saturating_sub(10);
                                hist.drain(..extra);
                            }
                            c.save_settings();
                            c.set_status(&format!("{name}: {value:.2} {}", tr!(unit)));
                        }
                        Err(e) => c.toast(&tr!("Benchmark failed: {err}", err = e), false),
                    }
                    c.st.borrow_mut().bench_running = None;
                    c.after_bench_change(&bid);
                    let next = c.st.borrow_mut().bench_queue.pop_front();
                    if let Some(next) = next {
                        c.run_bench(&next);
                    }
                }
            },
        );
    }

    fn after_bench_change(&self, bid: &str) {
        if self.st.borrow().page == format!("bench_{bid}") {
            self.render_page(false);
        } else {
            self.render_header();
        }
        self.render_chrome();
    }

    fn bench_start(&self) {
        let bid = match &self.st.borrow().spec {
            Some(Spec::Bench { bench, .. }) => bench.clone(),
            _ => return,
        };
        self.run_bench(&bid);
    }

    fn run_all_benchmarks(&self) {
        if self.st.borrow().bench_running.is_some() {
            return;
        }
        let mut ids: VecDeque<String> = bench::BENCHMARKS.iter().map(|b| b.0.to_string()).collect();
        let first = ids.pop_front().unwrap();
        self.st.borrow_mut().bench_queue = ids;
        self.run_bench(&first);
    }

    // ---- stability test -------------------------------------------------
    fn update_thermal_wanted(&self) {
        let st = self.st.borrow();
        st.thermal_wanted.store(st.page == "sensor" || st.stab.is_some(), Ordering::Relaxed);
    }

    fn open_stability(&self) {
        self.st.borrow_mut().stab = Some(Stab { stop: None, start: None, load: VecDeque::new(), temp: VecDeque::new() });
        self.update_thermal_wanted();
        self.open_dialog("stability");
        self.stab_tick(false);
    }

    fn stab_start(&self) {
        {
            let mut st = self.st.borrow_mut();
            let Some(stab) = st.stab.as_mut() else { return };
            if stab.start.is_some() {
                return;
            }
            let stop = Arc::new(AtomicBool::new(false));
            bench::start_stress(stop.clone());
            stab.stop = Some(stop);
            stab.start = Some(Instant::now());
        }
        self.stab_tick(false);
    }

    fn stab_stop(&self) {
        {
            let mut st = self.st.borrow_mut();
            let Some(stab) = st.stab.as_mut() else { return };
            if let Some(stop) = stab.stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            stab.start = None;
        }
        self.stab_tick(false);
    }

    /// Repaint the stability dialog; `sample` adds the current load and temperature.
    fn stab_tick(&self, sample: bool) {
        let mut st = self.st.borrow_mut();
        let st = &mut *st;
        let Some(stab) = st.stab.as_mut() else { return };
        if sample {
            stab.load.push_back(st.live.as_ref().map(|s| s.cpu_total).unwrap_or(0.0));
            stab.temp.push_back(st.zones.as_ref().and_then(|z| z.iter().map(|z| z.1).reduce(f64::max)));
            while stab.load.len() > GRAPH_N {
                stab.load.pop_front();
            }
            while stab.temp.len() > GRAPH_N {
                stab.temp.pop_front();
            }
        }
        let running = stab.start.is_some();
        let s = st.live.as_ref();
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_st_running(running);
        ui.set_st_status(ss(if running { tr!("Running") } else { tr!("Idle") }));
        ui.set_st_elapsed(ss(stab.start.and_then(|t| fmt::fdur(Some(t.elapsed().as_secs_f64()))).unwrap_or_else(|| "—".into())));
        ui.set_st_load(ss(s.map(|s| format!("{:.0} %", s.cpu_total)).unwrap_or_else(|| "—".into())));
        ui.set_st_clock(ss(fmt::fmhz(s.and_then(|s| s.freq)).unwrap_or_else(|| "—".into())));
        let last_temp = stab.temp.iter().rev().flatten().next();
        ui.set_st_temp(ss(last_temp.map(|t| format!("{t:.1} °C")).unwrap_or_else(|| tr!("n/a"))));
        let load: VecDeque<Option<f64>> = stab.load.iter().map(|v| Some(*v)).collect();
        ui.set_st_load_path(ss(graph_path(&load)));
        ui.set_st_temp_path(ss(graph_path(&stab.temp)));
    }

    // ---- reports --------------------------------------------------------
    fn open_report(&self) {
        let (leaf, title) = {
            let st = self.st.borrow();
            (is_leaf(&st.page), title_of(&st.page))
        };
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_rep_scope(if leaf { "page".into() } else { "full".into() });
        ui.set_rep_format("html".into());
        ui.set_rep_private(false);
        ui.set_rep_page_label(ss(tr!("Current page: {title}", title = title)));
        self.open_dialog("report");
    }

    fn report_save(&self) {
        let app = self.app();
        let ui = app.global::<Ui>();
        let (scope, fmt, hide) = (ui.get_rep_scope().to_string(), ui.get_rep_format().to_string(), ui.get_rep_private());
        self.close_dialog();
        self.save_report(&scope, &fmt, hide);
    }

    fn report_pages(&self, scope: &str, hide: bool) -> Vec<String> {
        let ids: Vec<String> = if scope == "page" { vec![self.st.borrow().page.clone()] } else { pages::leaves().iter().map(|s| s.to_string()).collect() };
        ids.into_iter().filter(|p| !hide || !collect::PRIVATE_PAGES.contains(&p.as_str())).collect()
    }

    fn machine_name(&self) -> Option<String> {
        self.st.borrow().data.g("names").s("netbios").filter(|s| !s.is_empty())
    }

    /// The report text (every page the report needs is read already).
    fn build_report(&self, scope: &str, fmt: &str, hide: bool) -> String {
        let ids = self.report_pages(scope, hide);
        let stamp = fmt::fdatetime(Some(chrono::Local::now().naive_local())).unwrap_or_default();
        let machine = if hide { "PC".to_string() } else { self.machine_name().or_else(|| std::env::var("COMPUTERNAME").ok()).unwrap_or_else(|| "PC".into()) };
        let mut parts = Vec::new();
        for pid in &ids {
            let spec = self.safe_build(pid);
            let title = match parent_of(pid) {
                Some(p) if scope == "full" => format!("{} / {}", title_of(p), title_of(pid)),
                _ => title_of(pid),
            };
            parts.push(if fmt == "html" { report::spec_html(&title, &spec) } else { report::spec_text(&title, &spec) });
        }
        let head = tr!("{app} report — {machine}", app = APP_NAME, machine = machine);
        let sub = tr!("Created {date} by {app} {v}", date = stamp, app = APP_NAME, v = APP_VERSION);
        if parts.is_empty() {
            parts.push(tr!("This page is left out of reports without personal data."));
        }
        let text = if fmt == "html" {
            format!("{}{}\n</body></html>\n", report::html_head(&report::escape(&head), &report::escape(&sub)), parts.join("\n"))
        } else {
            format!("{head}\n{sub}\n\n\n{}", parts.join("\n\n"))
        };
        if hide { collect::hide_private(&text, &collect::private_values(&self.st.borrow().data)) } else { text }
    }

    /// Read what the pages of a report still need, then `then` on the UI thread.
    fn read_needs(&self, ids: &[String], then: impl FnOnce(&Ctx) + Send + 'static) {
        let (health, procs, conns) = {
            let st = self.st.borrow();
            let wants = |p: &str| ids.iter().any(|i| i == p) && !need_ready(&st, p);
            (wants("physical"), wants("processes"), wants("connections"))
        };
        work(
            move || {
                (
                    health.then(collect::disk_health),
                    procs.then(collect::processes),
                    conns.then(collect::connections),
                )
            },
            move |c, (h, p, n)| {
                {
                    let mut st = c.st.borrow_mut();
                    if h.is_some() {
                        st.diskhealth = h;
                    }
                    if p.is_some() {
                        st.processes = p;
                    }
                    if n.is_some() {
                        st.connections = n;
                    }
                }
                then(c);
            },
        );
    }

    fn save_report(&self, scope: &str, fmt: &str, hide: bool) {
        if self.st.borrow().loading {
            self.toast(&tr!("Wait until the system information is read."), false);
            return;
        }
        self.set_status(&tr!("Preparing report…"));
        let ids = self.report_pages(scope, hide);
        let (scope, fmt) = (scope.to_string(), fmt.to_string());
        self.read_needs(&ids, move |c| {
            let content = match catch_unwind(AssertUnwindSafe(|| c.build_report(&scope, &fmt, hide))) {
                Ok(t) => t,
                Err(e) => {
                    c.set_status("");
                    c.toast(&tr!("Couldn't save the report: {err}", err = panic_text(e)), false);
                    return;
                }
            };
            let name = if scope == "page" { title_of(&c.st.borrow().page) } else { tr!("Full report") };
            let machine = if hide { "PC".to_string() } else { c.machine_name().unwrap_or_else(|| "PC".into()) };
            let file_name: String = format!("{APP_NAME} {machine} - {name}.{fmt}").chars().map(|ch| if r#"\/:*?"<>|"#.contains(ch) { '_' } else { ch }).collect();
            let picked = rfd::FileDialog::new().set_title(tr!("Save report")).set_file_name(&file_name).add_filter(fmt.to_uppercase(), &[fmt.as_str()]).save_file();
            let Some(mut path) = picked else {
                c.set_status("");
                return;
            };
            if !path.to_string_lossy().to_lowercase().ends_with(&format!(".{fmt}")) {
                path = PathBuf::from(format!("{}.{fmt}", path.display()));
            }
            let bytes = if fmt == "txt" { format!("\u{feff}{content}") } else { content };
            if let Err(e) = std::fs::write(&path, bytes) {
                c.set_status("");
                c.toast(&tr!("Couldn't save the report: {err}", err = e), false);
                return;
            }
            let shown = path.display().to_string();
            c.set_status(&tr!("Report saved: {path}", path = shown));
            c.toast_with(&tr!("Report saved: {path}", path = shown), true, Some(shown));
        });
    }

    // ---- settings -------------------------------------------------------
    fn open_settings(&self) {
        self.render_settings_now();
        self.open_dialog("settings");
    }

    fn render_settings(&self) {
        if self.app().global::<Ui>().get_dialog() == "settings" {
            self.render_settings_now();
        }
    }

    fn render_settings_now(&self) {
        let st = self.st.borrow();
        let s = &st.settings;
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_set_mode(THEMES.iter().position(|t| t.0 == s.mode).unwrap_or(0) as i32);
        ui.set_set_accent(ACCENTS.iter().position(|a| a.0 == s.accent).unwrap_or(0) as i32);
        ui.set_set_color(s.accent == "color");
        let swatch = palette::accent_source(&s.accent_color).unwrap_or_else(|| palette::BLUE.to_string());
        ui.set_set_swatch(palette::color(&swatch));
        ui.set_set_can_reset(!s.accent_color.is_empty());
    }

    fn open_color_picker(&self) {
        let current = {
            let st = self.st.borrow();
            if st.settings.accent_color.is_empty() { palette::BLUE.to_string() } else { st.settings.accent_color.clone() }
        };
        let picker = scope_common::picker::Picker::new(&current);
        let show = self.st.borrow().picker_show.clone();
        if let Some(show) = show {
            show(&picker);
        }
        *self.st.borrow().picker.borrow_mut() = Some(picker);
        self.close_menu();
        self.app().global::<Ui>().set_picker_open(true);
    }

    fn picker_close(&self, apply: bool) {
        let value = self.st.borrow().picker.borrow_mut().take().map(|p| p.value());
        self.app().global::<Ui>().set_picker_open(false);
        if apply
            && let Some(v) = value {
                self.set_accent_color(&v);
            }
        self.app().invoke_focus_keys();
    }

    // ---- about ----------------------------------------------------------
    fn open_about(&self) {
        let path = self.st.borrow().settings_path.display().to_string();
        let app = self.app();
        let ui = app.global::<Ui>();
        ui.set_dlg_title(ss(tr!("About {app}", app = APP_NAME)));
        ui.set_about_version(ss(tr!("Version {v} · by bpsx444", v = APP_VERSION)));
        ui.set_about_tech(ss("Rust · Slint 1.19"));
        ui.set_about_settings(ss(tr!("Settings: {path}", path = path)));
        self.open_dialog("about");
    }

    // ---- live ticker ----------------------------------------------------
    fn on_live(&self, snap: Live) {
        self.st.borrow_mut().live = Some(snap);
        self.render_status();
        self.update_live();
        self.stab_tick(true);
        let follow_system = {
            let st = self.st.borrow();
            st.settings.mode == "system" && st.system_dark != palette::system_dark()
        };
        if follow_system {
            self.apply_theme();
        }
    }

    // ---- keyboard -------------------------------------------------------
    fn on_key(&self, text: &str, ctrl: bool, alt: bool, shift: bool) -> bool {
        use slint::platform::Key;
        let is = |k: Key| text == SharedString::from(k).as_str();
        let letter = |c: char| {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                // Ctrl+letter may arrive as the control character (Ctrl+C = U+0003)
                (Some(ch), None) => ch.eq_ignore_ascii_case(&c) || ch as u32 == c.to_ascii_uppercase() as u32 - 64,
                _ => false,
            }
        };
        if is(Key::Escape) {
            let app = self.app();
            let ui = app.global::<Ui>();
            if ui.get_menu_open() {
                self.close_menu();
            } else if ui.get_picker_open() {
                self.picker_close(false);
            } else if !ui.get_dialog().is_empty() {
                self.close_dialog();
            } else {
                return false;
            }
            return true;
        }
        if !self.app().global::<Ui>().get_dialog().is_empty() || self.app().global::<Ui>().get_picker_open() {
            return false;
        }
        if is(Key::F5) {
            self.refresh();
        } else if alt && is(Key::LeftArrow) {
            self.go_back();
        } else if alt && is(Key::RightArrow) {
            self.go_forward();
        } else if ctrl && letter('c') && shift {
            self.copy_page();
        } else if ctrl && letter('c') && !self.st.borrow().filter_focus {
            self.copy_selected();
        } else if ctrl && letter('s') {
            self.open_report();
        } else if ctrl && letter('d') {
            self.toggle_favorite();
        } else if ctrl && letter('f') {
            self.focus_filter();
        } else {
            return false;
        }
        true
    }

    // ---- assemble -------------------------------------------------------
    fn render_all(&self) {
        self.render_chrome();
        self.render_tree();
        self.render_page(true);
        self.render_status();
        self.render_settings();
    }

    fn wire(&self) {
        let app = self.app();
        let ui = app.global::<Ui>();
        macro_rules! on {
            ($setter:ident, |$c:ident $(, $arg:ident)*| $body:expr) => {{
                let me = self.clone();
                ui.$setter(move |$($arg),*| {
                    let $c = &me;
                    $body
                });
            }};
        }
        on!(on_menu_title, |c, i, x| c.open_menu(i as usize, x));
        on!(on_menu_close, |c| c.close_menu());
        on!(on_menu_activate, |c, id| c.menu_activate(&id));
        on!(on_submenu, |c, id, y| c.open_submenu(&id, y));
        on!(on_tool, |c, id| match id.as_str() {
            "back" => c.go_back(),
            "forward" => c.go_forward(),
            "up" => c.go_up(),
            "refresh" => c.refresh(),
            "report" => c.open_report(),
            "favorite" => c.toggle_favorite(),
            "stability" => c.open_stability(),
            "benchmark" => c.navigate("benchmark", true),
            "sensor" => c.navigate("sensor", true),
            "about" => c.open_about(),
            _ => {}
        });
        on!(on_tab_clicked, |c, key| {
            c.st.borrow_mut().tab = key.to_string();
            c.render_tree();
        });
        on!(on_tree_clicked, |c, id| c.tree_clicked(&id));
        on!(on_tree_toggle, |c, id| c.tree_toggle(&id));
        on!(on_tile_clicked, |c, id| c.navigate(&id, true));
        on!(on_field_clicked, |c, i| c.select_field(i as usize));
        on!(on_row_clicked, |c, i| c.select_row(i as usize));
        on!(on_row_double_clicked, |c, i| {
            c.select_row(i as usize);
            c.row_double_clicked(i as usize);
        });
        on!(on_sort, |c, i| c.sort(i as usize));
        on!(on_filter_edited, |c, t| c.on_filter(&t));
        on!(on_filter_focus, |c, f| c.st.borrow_mut().filter_focus = f);
        on!(on_bench_start, |c| c.bench_start());
        on!(on_toast_action_clicked, |c| {
            let path = c.st.borrow_mut().toast_path.take();
            c.hide_toast();
            if let Some(p) = path {
                win::shell_open(&p);
            }
        });
        on!(on_dialog_action, |c, i| c.service_dialog_action(i as usize));
        on!(on_dialog_close, |c| c.close_dialog());
        on!(on_confirm_yes_clicked, |c| c.confirm_yes());
        on!(on_st_start, |c| c.stab_start());
        on!(on_st_stop, |c| c.stab_stop());
        on!(on_report_save, |c| c.report_save());
        on!(on_set_mode_picked, |c, i| c.set_mode(THEMES[(i as usize).min(2)].0));
        on!(on_set_accent_picked, |c, i| c.set_accent(ACCENTS[(i as usize).min(1)].0));
        on!(on_set_change, |c| c.open_color_picker());
        on!(on_set_reset, |c| c.set_accent_color(""));
        on!(on_picker_apply, |c| c.picker_close(true));
        on!(on_picker_cancel, |c| c.picker_close(false));
        on!(on_key, |c, e| c.on_key(&e.text, e.modifiers.control, e.modifiers.alt, e.modifiers.shift));
    }
}

// ---------------------------------------------------------------------------
//  Background loops
// ---------------------------------------------------------------------------
/// One live snapshot per second (CPU, memory, rates) for the status bar, the Sensor
/// page and the stability test.
fn start_ticker() {
    std::thread::spawn(|| {
        let mut sampler = live::Sampler::new();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let snap = sampler.snapshot();
            if slint::invoke_from_event_loop(move || with_ctx(|c| c.on_live(snap))).is_err() {
                return;
            }
        }
    });
}

/// ACPI temperatures every 4 s while the Sensor page or the stability test wants them.
/// A machine that reports none is not asked again.
fn start_thermal(wanted: Arc<AtomicBool>) {
    std::thread::spawn(move || loop {
        if wanted.load(Ordering::Relaxed) {
            let zones = collect::thermal();
            let none = zones.is_empty();
            let alive = slint::invoke_from_event_loop(move || {
                with_ctx(|c| {
                    c.st.borrow_mut().zones = Some(zones);
                    c.update_live();
                })
            });
            if none || alive.is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(4));
        } else {
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

// ---------------------------------------------------------------------------
//  Developer self-test: SPEC64_SELFTEST=1 opens every page and dialog
// ---------------------------------------------------------------------------
type TestStep = (String, Box<dyn Fn(&Ctx)>, u64);

fn selftest_steps() -> Vec<TestStep> {
    let mut steps: Vec<TestStep> = Vec::new();
    let mut add = |name: &str, f: Box<dyn Fn(&Ctx)>, wait: u64| steps.push((name.to_string(), f, wait));
    let mut ids: Vec<&'static str> = vec![ROOT];
    ids.extend(pages::nodes().iter().map(|n| n.id));
    for pid in ids {
        let wait = if pages::NEEDS.contains(&pid) { 2500 } else { 150 };
        add(&format!("page {pid}"), Box::new(move |c| c.navigate(pid, true)), wait);
    }
    add("sort table", Box::new(|c| {
        c.navigate("services", true);
        c.sort(2);
        c.sort(2);
    }), 300);
    add("filter table", Box::new(|c| c.on_filter("win")), 300);
    add("select row", Box::new(|c| c.select_row(0)), 100);
    add("service dialog", Box::new(|c| c.row_double_clicked(0)), 300);
    add("close dialog", Box::new(|c| c.close_dialog()), 100);
    for fmt in ["txt", "html"] {
        add(&format!("full report {fmt}"), Box::new(move |c| {
            let ids = c.report_pages("full", false);
            c.read_needs(&ids, move |c| {
                let text = c.build_report("full", fmt, false);
                let hidden = c.build_report("full", fmt, true);
                let out = std::env::temp_dir().join(format!("spec64-selftest.{fmt}"));
                let _ = std::fs::write(&out, &text);
                println!("[selftest]      report {fmt}: {} chars ({} private) -> {}", text.len(), hidden.len(), out.display());
            });
        }), 3000);
    }
    add("report dialog", Box::new(|c| c.open_report()), 200);
    add("close dialog", Box::new(|c| c.close_dialog()), 100);
    add("about", Box::new(|c| c.open_about()), 200);
    add("close about", Box::new(|c| c.close_dialog()), 100);
    add("menus", Box::new(|c| {
        for i in 0..MENUS.len() {
            c.open_menu(i, 10.0);
        }
        c.open_submenu("language", 100.0);
    }), 200);
    add("close menu", Box::new(|c| c.close_menu()), 100);
    add("stability open", Box::new(|c| c.open_stability()), 200);
    add("stability start", Box::new(|c| c.stab_start()), 2500);
    add("stability stop", Box::new(|c| c.stab_stop()), 200);
    add("stability close", Box::new(|c| c.close_dialog()), 100);
    add("favorite on", Box::new(|c| {
        c.navigate("cpu", true);
        c.toggle_favorite();
    }), 100);
    add("favorites tab", Box::new(|c| {
        c.st.borrow_mut().tab = "favorites".into();
        c.render_tree();
    }), 100);
    add("favorite off", Box::new(|c| c.toggle_favorite()), 100);
    add("menu tab", Box::new(|c| {
        c.st.borrow_mut().tab = "menu".into();
        c.render_tree();
    }), 100);
    add("back / forward", Box::new(|c| {
        c.go_back();
        c.go_forward();
        c.go_up();
    }), 100);
    add("copy page", Box::new(|c| c.copy_page()), 100);
    add("settings", Box::new(|c| c.open_settings()), 200);
    add("accent mono", Box::new(|c| c.set_accent("mono")), 300);
    add("accent colour", Box::new(|c| c.set_accent("color")), 300);
    add("custom accent", Box::new(|c| c.set_accent_color("#7A3CFF")), 300);
    add("windows accent", Box::new(|c| c.set_accent_color(palette::WINDOWS)), 300);
    add("colour picker", Box::new(|c| c.open_color_picker()), 500);
    add("close picker", Box::new(|c| c.picker_close(false)), 100);
    add("reset accent", Box::new(|c| c.set_accent_color("")), 300);
    add("close settings", Box::new(|c| c.close_dialog()), 100);
    add("light", Box::new(|c| c.set_mode("light")), 400);
    add("dark", Box::new(|c| c.set_mode("dark")), 400);
    add("english", Box::new(|c| c.set_language("en")), 200);
    add("russian", Box::new(|c| c.set_language("ru")), 200);
    for code in ["uk", "es", "zh", "auto"] {
        add(&format!("language {code}"), Box::new(move |c| c.set_language(code)), 200);
    }
    add("sensor live", Box::new(|c| c.navigate("sensor", true)), 3000);
    if let Ok(target) = std::env::var("SPEC64_SELFTEST_PAGE") {
        add(&format!("stay on {target}"), Box::new(move |c| c.navigate(&target, true)), 1500);
    }
    // Leave a popup open for the screenshot: settings | about | report | stability | picker | menu.
    if let Ok(what) = std::env::var("SPEC64_SELFTEST_OPEN") {
        add(&format!("open {what}"), Box::new(move |c| match what.as_str() {
            "settings" => c.open_settings(),
            "about" => c.open_about(),
            "report" => c.open_report(),
            "stability" => {
                c.open_stability();
                c.stab_start();
            }
            "picker" => c.open_color_picker(),
            "menu" => {
                c.open_menu(2, 120.0);
                c.open_submenu("language", 5.0 * 36.0 + 9.0 + 4.0);
            }
            _ => {}
        }), 4000);
    }
    steps
}

fn run_selftest(steps: Rc<Vec<TestStep>>, i: usize) {
    with_ctx(|c| {
        if c.st.borrow().loading {
            let s = steps.clone();
            scope_common::after(200, move || run_selftest(s, i));
            return;
        }
        let Some((name, f, wait)) = steps.get(i) else {
            println!("[selftest] done");
            finish_selftest(c);
            return;
        };
        c.st.borrow_mut().errors.clear();
        match catch_unwind(AssertUnwindSafe(|| f(c))) {
            Ok(()) => println!("[selftest] ok   {name}"),
            Err(e) => println!("[selftest] FAIL {name}\n{}", panic_text(e)),
        }
        for (pid, err) in c.st.borrow().errors.iter() {
            println!("[selftest] FAIL build {pid}\n{err}");
        }
        let s = steps.clone();
        scope_common::after(*wait, move || run_selftest(s, i + 1));
    });
}

fn finish_selftest(c: &Ctx) {
    if let Ok(path) = std::env::var("SPEC64_SCREENSHOT") {
        match scope_common::snapshot(c.app().window(), &path) {
            Ok(()) => println!("[selftest] screenshot -> {path}"),
            Err(e) => println!("[selftest] screenshot failed: {e}"),
        }
    }
    if std::env::var_os("SPEC64_SELFTEST_EXIT").is_some() {
        c.exit_app();
    }
}

// ---------------------------------------------------------------------------
//  main
// ---------------------------------------------------------------------------
fn main() {
    i18n::init(&[
        ("ru", include_str!("../lang/ru.json")),
        ("uk", include_str!("../lang/uk.json")),
        ("es", include_str!("../lang/es.json")),
        ("zh", include_str!("../lang/zh.json")),
    ]);
    let data_dir = cfg::data_dir(APP_NAME);
    // Spec64 was SpecScope: its settings folder moves over once.
    let old_dir = cfg::data_dir("SpecScope");
    if !data_dir.exists() && old_dir.is_dir() {
        let _ = std::fs::rename(&old_dir, &data_dir);
    }
    let settings_path = cfg::settings_path("SPEC64_SETTINGS", &data_dir);
    let (settings, issue) = load_settings(&settings_path);
    let lang = i18n::set_language(&settings.language, &win::ui_language());

    let app = AppWindow::new().expect("cannot create the window");
    app.global::<T>().on_lookup(|text, lang| ss(i18n::lookup(&text, &lang)));
    app.global::<T>().set_lang(ss(&lang));
    app.global::<Theme>().set_reduced(scope_common::reduced_motion());

    let thermal_wanted = Arc::new(AtomicBool::new(false));
    let state = State {
        page: settings.page.clone(),
        open: settings.open.iter().cloned().collect(),
        settings,
        settings_path: settings_path.clone(),
        admin: win::is_admin(),
        data: Map::new(),
        services: Vec::new(),
        diskhealth: None,
        processes: None,
        connections: None,
        zones: None,
        live: None,
        back: Vec::new(),
        fwd: Vec::new(),
        loading: true,
        tab: "menu".into(),
        filter: String::new(),
        filter_focus: false,
        sort: HashMap::new(),
        spec: None,
        field_keys: Vec::new(),
        fields: Rc::new(VecModel::default()),
        shown: Vec::new(),
        rows: Rc::new(VecModel::default()),
        selected: None,
        sel_text: None,
        status: String::new(),
        errors: HashMap::new(),
        need_loading: HashSet::new(),
        bench_running: None,
        bench_queue: VecDeque::new(),
        stab: None,
        thermal_wanted: thermal_wanted.clone(),
        menu: None,
        confirm: None,
        svc_actions: Vec::new(),
        svc: None,
        toast_gen: 0,
        toast_path: None,
        picker: Rc::new(RefCell::new(None)),
        picker_show: None,
        system_dark: false,
    };
    let ctx = Ctx { st: Rc::new(RefCell::new(state)), app: app.as_weak() };
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));

    let picker_state = ctx.st.borrow().picker.clone();
    let show = scope_common::wire_picker!(app, PickerBridge, PickerView, picker_state);
    ctx.st.borrow_mut().picker_show = Some(show);

    ctx.wire();
    ctx.apply_theme();
    ctx.update_thermal_wanted();
    ctx.render_all();
    ctx.load_all();
    if let Some(issue) = issue {
        let path = issue.bad.unwrap_or_else(|| settings_path.clone()).display().to_string();
        let msg = if issue.restored {
            tr!("The settings file was damaged. The last good copy is restored; the damaged file is kept: {path}", path = path)
        } else {
            tr!("The settings file was damaged, so defaults are in use. The damaged file is kept: {path}", path = path)
        };
        ctx.toast(&msg, false);
    }
    start_ticker();
    start_thermal(thermal_wanted);
    // Side mouse buttons: MB4 = back, MB5 = forward (hook thread -> UI thread).
    #[cfg(windows)]
    mouse::start(|forward| {
        let _ = slint::invoke_from_event_loop(move || with_ctx(|c| if forward { c.go_forward() } else { c.go_back() }));
    });

    if std::env::var_os("SPEC64_SELFTEST").is_some() {
        let steps = Rc::new(selftest_steps());
        scope_common::after(300, move || run_selftest(steps, 0));
    } else if std::env::var_os("SPEC64_SCREENSHOT").is_some() {
        fn when_loaded() {
            with_ctx(|c| {
                if c.st.borrow().loading {
                    scope_common::after(200, when_loaded);
                } else {
                    let c = c.clone();
                    scope_common::after(500, move || finish_selftest(&c));
                }
            });
        }
        scope_common::after(300, when_loaded);
    }

    app.run().expect("event loop failed");
    ctx.stab_stop();
    CTX.with(|c| *c.borrow_mut() = None);
}
