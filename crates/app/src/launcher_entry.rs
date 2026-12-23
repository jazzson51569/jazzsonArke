//! The launcher entry dialog ([docs/launcher.md], L-26): the fields of one command, filled from
//! the file or folder picked in the file list's menu ("Insert Arke quick launch"), as ALMRun's
//! command settings dialog does. Its markers (`@`, `>`, `+`, `?`, `#`, `!`, `^`) are the
//! advanced options, written in front of the line as ALMRun writes them.
//!
//! [docs/launcher.md]: ../../docs/launcher.md

use std::path::PathBuf;

use gpui::{
    AnyElement, App, AppContext, Bounds, ClickEvent, Context, FocusHandle, Focusable,
    KeyDownEvent, SharedString, Subscription, TitlebarOptions, Window, WindowBounds,
    WindowControlArea, WindowOptions, div, prelude::*, size,
};
use rust_i18n::t;

use crate::chrome::ChromeExt as _;
use crate::commands;
use crate::components::{Button, ButtonSize, Checkbox, field};
use crate::launcher::{CommandKind, Flags, LauncherCommand, LauncherStore};
use crate::platform::types::PickRequest;
use crate::text_input::TextInput;
use crate::theme::{self, UiFont as _};

/// The window's size at 100%, and the smallest it goes.
const WIDTH: f32 = 620.;
const HEIGHT: f32 = 486.;
const MIN_WIDTH: f32 = 520.;
const MIN_HEIGHT: f32 = 430.;

/// Opens the dialog for `path`, or points the one open at it: the file or folder the menu was
/// opened on.
pub(crate) fn open(
    path: PathBuf,
    explorer: gpui::WeakEntity<crate::explorer::Explorer>,
    cx: &mut App,
) {
    if let Some(window) = entry_window(cx) {
        let _ = window.update(cx, |this, window, cx| {
            this.show(path, cx);
            window.activate_window();
        });
        return;
    }
    crate::resident::leave();
    let store = LauncherStore::global(cx);
    let window_size = size(theme::scaled_px(WIDTH), theme::scaled_px(HEIGHT));
    let bounds = Bounds::centered(None, window_size, cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // Like the command manager: the title bar is drawn by us.
            titlebar: Some(TitlebarOptions {
                title: Some(t!("launcher.entry_title").to_string().into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_decorations: Some(crate::chrome::DECORATIONS),
            focus: true,
            app_id: crate::app_windows::window_app_id(),
            window_min_size: Some(size(
                theme::scaled_px(MIN_WIDTH),
                theme::scaled_px(MIN_HEIGHT),
            )),
            window_background: if theme::mica() {
                gpui::WindowBackgroundAppearance::MicaBackdrop
            } else {
                gpui::WindowBackgroundAppearance::Opaque
            },
            ..Default::default()
        },
        move |window, cx| {
            if let Some(hwnd) = crate::shell::window_ref(window) {
                crate::platform::sys::label_app_window(hwnd);
            }
            cx.new(|cx| LauncherEntry::new(store, path, explorer, window, cx))
        },
    );
    if let Err(err) = opened {
        log::error!("cannot open the launcher entry dialog: {err:#}");
    }
}

fn entry_window(cx: &App) -> Option<gpui::WindowHandle<LauncherEntry>> {
    cx.windows()
        .into_iter()
        .find_map(|window| window.downcast::<LauncherEntry>())
}

pub(crate) struct LauncherEntry {
    store: gpui::Entity<LauncherStore>,
    /// The file or folder the entry is made from.
    path: PathBuf,
    /// The window the menu was opened in, told when the entry is added (its toast).
    explorer: gpui::WeakEntity<crate::explorer::Explorer>,
    name: gpui::Entity<TextInput>,
    line: gpui::Entity<TextInput>,
    dir: gpui::Entity<TextInput>,
    desc: gpui::Entity<TextInput>,
    /// The key recorded, in the store's spelling (L-22), if one was.
    hotkey: Option<String>,
    flags: Flags,
    /// The next key becomes the hotkey, not the window's.
    recording: bool,
    recorder: FocusHandle,
    /// What the last action had to say (a name another command has, a key taken).
    status: Option<String>,
    /// A file dialog is open: the window must not close under it.
    picking: bool,
    _subscriptions: Vec<Subscription>,
}

impl LauncherEntry {
    fn new(
        store: gpui::Entity<LauncherStore>,
        path: PathBuf,
        explorer: gpui::WeakEntity<crate::explorer::Explorer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| TextInput::new(t!("col.name").to_string(), cx));
        let line = cx.new(|cx| TextInput::new(t!("launcher.manager_line").to_string(), cx));
        let dir = cx.new(|cx| TextInput::new(t!("launcher.manager_dir").to_string(), cx));
        let desc = cx.new(|cx| TextInput::new(t!("launcher.manager_desc").to_string(), cx));
        let mut this = Self {
            store,
            path: PathBuf::new(),
            explorer,
            name,
            line,
            dir,
            desc,
            hotkey: None,
            flags: Flags::default(),
            recording: false,
            recorder: cx.focus_handle(),
            status: None,
            picking: false,
            _subscriptions: Vec::new(),
        };
        this.show(path, cx);
        let focus = this.name.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        this
    }

    /// Puts `path`'s entry in the fields: its name, the quoted path as the line, the folder it is
    /// in, and no key or markers yet.
    fn show(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let entry = LauncherCommand::from_path(0, &path);
        self.path = path;
        self.name
            .update(cx, |input, cx| input.set_text(entry.name, cx));
        self.line
            .update(cx, |input, cx| input.set_text(entry.command, cx));
        self.dir
            .update(cx, |input, cx| input.set_text(entry.work_dir, cx));
        self.desc.update(cx, |input, cx| input.set_text("", cx));
        self.hotkey = None;
        self.flags = Flags::default();
        self.recording = false;
        self.status = None;
        cx.notify();
    }

    /// The fields as one command, and adding it: a name or a line that is there already is
    /// refused (L-6) and the dialog stays open.
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recording || self.picking {
            return;
        }
        let name = self.name.read(cx).committed_text().trim().to_owned();
        let line = self.line.read(cx).committed_text().trim().to_owned();
        let dir = self.dir.read(cx).committed_text().trim().to_owned();
        let desc = self.desc.read(cx).committed_text().trim().to_owned();
        if line.is_empty() {
            self.status = Some(t!("launcher.entry_no_command").to_string());
            cx.notify();
            return;
        }
        let command = self.flags.wrote(&line);
        let taken = {
            let store = self.store.read(cx);
            store.commands().iter().any(|other| {
                (!name.is_empty() && other.name == name) || other.command == command
            })
        };
        let entry = LauncherCommand {
            id: 0,
            name,
            kind: CommandKind::Program,
            command,
            work_dir: dir,
            desc,
            hotkey: self.hotkey.clone(),
            use_count: 0,
            last_used: None,
            enabled: true,
        };
        if taken {
            self.status = Some(t!("launcher.entry_taken").to_string());
            cx.notify();
            return;
        }
        let added = self.store.update(cx, |store, cx| store.add(vec![entry], cx));
        if added == 0 {
            self.status = Some(t!("launcher.entry_taken").to_string());
            cx.notify();
            return;
        }
        if let Some(explorer) = self.explorer.upgrade() {
            explorer.update(cx, |explorer, cx| {
                explorer.notice.text = Some(t!("launcher.added").into_owned());
                cx.notify();
            });
        }
        window.remove_window();
    }

    /// `line` after the file picked for it, quoted: a program, a shortcut or a file.
    fn browse_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = crate::launcher_window::shell(cx) else {
            return;
        };
        let owner = crate::shell::window_ref(window);
        let request = PickRequest {
            title: t!("launcher.add_title").to_string(),
            filter_name: t!("launcher.programs").to_string(),
            patterns: "*.exe;*.lnk;*.bat;*.cmd;*.com;*.*".to_owned(),
            folder: self.path.parent().map(PathBuf::from),
            folders: false,
        };
        let (tx, rx) = flume::bounded(1);
        self.picking = true;
        crate::explorer::spawn_thread("launcher-entry-pick", move || {
            let _ = tx.send(shell.pick_file(&request, owner));
        });
        cx.spawn(async move |this, cx| {
            let picked = rx.recv_async().await.ok().and_then(Result::ok).flatten();
            let _ = this.update(cx, |this, cx| {
                this.picking = false;
                if let Some(path) = picked {
                    let text = format!("\"{}\"", path.display());
                    this.line.update(cx, |input, cx| input.set_text(text, cx));
                    if this.dir.read(cx).committed_text().trim().is_empty()
                        && let Some(parent) = path.parent()
                    {
                        let parent = parent.display().to_string();
                        this.dir.update(cx, |input, cx| input.set_text(parent, cx));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The folder picked as the working folder.
    fn browse_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shell) = crate::launcher_window::shell(cx) else {
            return;
        };
        let owner = crate::shell::window_ref(window);
        let here = self.dir.read(cx).committed_text().trim().to_owned();
        let folder = (!here.is_empty())
            .then(|| PathBuf::from(&here))
            .or_else(|| self.path.parent().map(PathBuf::from));
        let request = PickRequest {
            title: t!("launcher.manager_dir").to_string(),
            filter_name: String::new(),
            patterns: String::new(),
            folder,
            folders: true,
        };
        let (tx, rx) = flume::bounded(1);
        self.picking = true;
        crate::explorer::spawn_thread("launcher-entry-pick-dir", move || {
            let _ = tx.send(shell.pick_file(&request, owner));
        });
        cx.spawn(async move |this, cx| {
            let picked = rx.recv_async().await.ok().and_then(Result::ok).flatten();
            let _ = this.update(cx, |this, cx| {
                this.picking = false;
                if let Some(path) = picked {
                    let text = path.display().to_string();
                    this.dir.update(cx, |input, cx| input.set_text(text, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Esc closes; while a key is recorded, the key is what is recorded (L-22).
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.recording {
            let keystroke = event.keystroke.clone();
            self.capture_hotkey(&keystroke, window, cx);
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "escape" && !self.picking {
            window.remove_window();
        }
    }

    fn start_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = true;
        self.status = Some(t!("launcher.hotkey_press").to_string());
        window.focus(&self.recorder, cx);
        cx.notify();
    }

    fn stop_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = false;
        let focus = self.name.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// The key pressed while recording: it becomes the entry's key, Esc gives up, and Delete (or
    /// Backspace) takes the key away (L-22).
    fn capture_hotkey(
        &mut self,
        keystroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if keystroke.key == "escape" {
            self.status = None;
            self.stop_recording(window, cx);
            return;
        }
        let bare = !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.shift
            && !keystroke.modifiers.platform;
        if bare && matches!(keystroke.key.as_str(), "delete" | "backspace") {
            self.hotkey = None;
            self.status = Some(t!("launcher.hotkey_cleared").to_string());
            self.stop_recording(window, cx);
            return;
        }
        let Some(chord) = commands::chord_of(keystroke) else {
            // Only a modifier so far: keep waiting for the key.
            return;
        };
        // A key that works in every program needs Control, Alt or Win (L-21), and one of Arke's
        // own shortcuts can't be taken over from under it (L-22).
        let usable = commands::assignable(keystroke)
            && crate::platform::hotkey::Chord::parse(&chord)
                .is_some_and(|chord| chord.has_command_modifier());
        if !usable {
            self.status = Some(t!("launcher.hotkey_needs_modifier").to_string());
            cx.notify();
            return;
        }
        let settings = crate::settings::SettingsStore::global(cx);
        let taken = commands::holder(&chord, "", &settings.read(cx).settings.shortcuts).is_some()
            || self
                .store
                .read(cx)
                .commands()
                .iter()
                .any(|command| command.hotkey.as_deref() == Some(chord.as_str()));
        if taken {
            self.status = Some(t!("launcher.hotkey_taken").to_string());
            cx.notify();
            return;
        }
        self.hotkey = Some(chord);
        self.status = Some(t!("launcher.hotkey_set").to_string());
        self.stop_recording(window, cx);
    }

    fn title_bar() -> AnyElement {
        div()
            .flex_none()
            .h(theme::s_32() + theme::s_16())
            .flex()
            .items_center()
            .child(
                div()
                    .id("launcher-entry-titlebar")
                    .caption_area(WindowControlArea::Drag)
                    .flex_1()
                    .h_full()
                    .px(theme::s_16())
                    .flex()
                    .items_center()
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child(t!("launcher.entry_title").to_string()),
            )
            .into_any_element()
    }

    fn label(text: SharedString) -> impl IntoElement {
        div()
            .w(theme::s_32() * 3.)
            .flex_none()
            .truncate()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(text)
    }

    /// One of the advanced options: its marker goes in front of the line (L-26).
    fn option(
        id: &'static str,
        label: SharedString,
        on: bool,
        cx: &mut Context<Self>,
        set: fn(&mut Flags, bool),
    ) -> AnyElement {
        let this = cx.entity().downgrade();
        Checkbox::new(id, label, on)
            .on_toggle(move |want, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    set(&mut this.flags, want);
                    cx.notify();
                });
            })
            .into_any_element()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "The fields and the options of one dialog, in the order they show"
    )]
    fn details(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let hotkey = self.hotkey.as_deref().map_or_else(
            || t!("launcher.manager_no_hotkey").to_string(),
            |hotkey| commands::display(hotkey, cx),
        );
        let flags = self.flags;
        let options = div()
            .flex()
            .flex_wrap()
            .gap_x(theme::s_16())
            .gap_y(theme::s_8())
            .child(Self::option(
                "entry-hidden",
                t!("launcher.entry_hidden").into(),
                flags.hidden,
                cx,
                |flags, on| flags.hidden = on,
            ))
            .child(Self::option(
                "entry-elevated",
                t!("launcher.entry_elevated").into(),
                flags.elevated,
                cx,
                |flags, on| flags.elevated = on,
            ))
            .child(Self::option(
                "entry-single",
                t!("launcher.entry_single").into(),
                flags.single,
                cx,
                |flags, on| flags.single = on,
            ))
            .child(Self::option(
                "entry-args",
                t!("launcher.entry_args").into(),
                flags.args,
                cx,
                |flags, on| flags.args = on,
            ))
            .child(Self::option(
                "entry-debug",
                t!("launcher.entry_debug").into(),
                flags.debug,
                cx,
                |flags, on| flags.debug = on,
            ))
            .child(Self::option(
                "entry-console",
                t!("launcher.entry_console").into(),
                flags.console,
                cx,
                |flags, on| flags.console = on,
            ))
            .child(Self::option(
                "entry-force64",
                t!("launcher.entry_force64").into(),
                flags.force64,
                cx,
                |flags, on| flags.force64 = on,
            ));
        div()
            .flex_1()
            .min_h_0()
            .px(theme::s_16())
            .py(theme::s_8())
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(Self::label(t!("col.name").to_string().into()))
                    .child(field(&self.name, window, cx).flex_1()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(Self::label(
                        t!("launcher.manager_hotkey").to_string().into(),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(hotkey),
                    )
                    .child(
                        Button::new("entry-record", t!("launcher.manager_record").to_string())
                            .size(ButtonSize::Small)
                            .disabled(self.recording)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.start_recording(window, cx);
                            })),
                    )
                    .child(
                        Button::new("entry-clear", t!("launcher.manager_clear").to_string())
                            .size(ButtonSize::Small)
                            .disabled(self.hotkey.is_none())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.hotkey = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(Self::label(t!("launcher.manager_desc").to_string().into()))
                    .child(field(&self.desc, window, cx).flex_1()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(Self::label(
                        t!("launcher.manager_line").to_string().into(),
                    ))
                    .child(field(&self.line, window, cx).flex_1())
                    .child(
                        Button::new("entry-browse", t!("settings.browse").to_string())
                            .size(ButtonSize::Small)
                            .disabled(self.picking)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.browse_line(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(Self::label(t!("launcher.manager_dir").to_string().into()))
                    .child(field(&self.dir, window, cx).flex_1())
                    .child(
                        Button::new("entry-browse-dir", t!("settings.browse").to_string())
                            .size(ButtonSize::Small)
                            .disabled(self.picking)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.browse_dir(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .pt(theme::s_8())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("launcher.entry_advanced").to_string()),
            )
            .child(options)
            .when_some(self.status.clone(), |d, status| {
                d.child(
                    div()
                        .pt(theme::s_4())
                        .text_size(theme::fs_12())
                        .text_color(theme::signal())
                        .child(status),
                )
            })
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_none()
            .px(theme::s_16())
            .py(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .border_t_1()
            .border_color(theme::line())
            .child(div().flex_1())
            .child(
                Button::new("entry-cancel", t!("props.cancel").to_string())
                    .disabled(self.picking)
                    .on_click(cx.listener(|_, _: &ClickEvent, window, _| window.remove_window())),
            )
            .child(
                Button::new("entry-save", t!("launcher.entry_ok").to_string())
                    .variant(crate::components::ButtonVariant::Primary)
                    .disabled(self.picking)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.save(window, cx);
                    })),
            )
            .into_any_element()
    }
}

impl Render for LauncherEntry {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("launcher-entry")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::frame())
            .ui_font()
            .text_size(theme::fs_13())
            .text_color(theme::text())
            // Focused while a hotkey is recorded, so the fields don't take the keys.
            .track_focus(&self.recorder)
            .on_key_down(cx.listener(Self::key_down))
            .child(Self::title_bar())
            .child(self.details(window, cx))
            .child(self.footer(cx))
            .children(crate::chrome::resize_frame(window))
    }
}
