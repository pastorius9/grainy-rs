//! Keyboard shortcuts: the oracle's table (`grainy_i18n::shortcuts::TABLE`, port of luma/shortcut_list.py) plus
//! Grainy RS's Lightroom-parity additions ([`EXTRA`] and Shift+key Auto-Advance). Each row runs its
//! [`crate::commands`] command with the key that was pressed.

use std::sync::OnceLock;

use eframe::egui::{self, Event, Key, Modifiers};
use grainy_i18n::shortcuts::{Shortcut, TABLE};
use grainy_i18n::Platform;

use crate::commands::{self, Invocation};
use crate::context::{AppContext, Mode};

const fn extra_row(
    group: &'static str,
    keys: &'static [&'static str],
    text: &'static str,
    command: &'static str,
    label: &'static str,
    repeat: bool,
) -> Shortcut {
    Shortcut { group, keys, text, command, label, repeat, focus: false }
}

/// Lightroom Classic shortcuts added by Grainy RS without modifying the oracle's [`TABLE`].
/// Every key here is checked not to clash with [`TABLE`].
pub static EXTRA: &[Shortcut] = &[
    extra_row("화면 보기", &["E"], "크게 보기 (루페)", "view.loupe", "", false),
    extra_row("화면 보기", &["N"], "선택 사진 모아보기", "view.survey", "", false),
    extra_row("화면 보기", &["Y"], "보정 전·후 나란히 보기", "view.before_after", "", false),
    extra_row("화면 보기", &["S"], "소프트 프루핑 켜기·끄기", "view.soft_proof", "", false),
    extra_row("화면 보기", &["Ctrl+L"], "필터 바 켜기·끄기", "view.filter_bar", "", false),
    extra_row("화면 보기", &["Ctrl+F"], "검색창으로 이동", "view.focus_search", "", false),
    extra_row("현상", &["V"], "흑백 · 컬러 전환", "develop.toggle_monochrome", "", false),
    extra_row("현상", &["Ctrl+Shift+R"], "보정 초기화", "develop.reset", "", false),
    extra_row("현상", &["Ctrl+Shift+S"], "현재 보정 → 선택 사진 동기화", "sync.selected", "", false),
    extra_row("현상", &["Ctrl+N"], "현재 보정 스냅샷 저장", "snapshots.save", "", false),
    extra_row("분류", &["Ctrl+B"], "빠른 컬렉션 보기", "collections.quick_show", "", false),
    extra_row("분류", &["Ctrl+G"], "선택 사진 스택으로 묶기", "stacks.stack", "", false),
    extra_row("분류", &["Ctrl+Shift+G"], "선택 사진 스택 해제", "stacks.unstack", "", false),
    extra_row("분류", &["Ctrl+Shift+N"], "새 컬렉션 만들기", "collections.new", "", false),
    extra_row("파일", &["Ctrl+R"], "탐색기·Finder에서 폴더 열기", "photo.show_folder", "", false),
    extra_row("파일", &["Ctrl+Alt+E"], "외부 편집기로 편집", "photo.edit_in", "", false),
];

/// Shift+key Auto-Advance culling bindings (Lightroom Classic parity: Shift+P/X/U/0–9 advance to the next photo).
static AUTO_ADVANCE: &[Shortcut] = &[
    extra_row("분류", &["Shift+P"], "선택 표시 후 다음 사진", "cull.pick", "", true),
    extra_row("분류", &["Shift+X"], "제외 표시 후 다음 사진", "cull.reject", "", true),
    extra_row("분류", &["Shift+U"], "표시 해제 후 다음 사진", "cull.unflag", "", true),
    extra_row(
        "분류",
        &["Shift+0", "Shift+1", "Shift+2", "Shift+3", "Shift+4", "Shift+5"],
        "별점 0–5 후 다음 사진",
        "cull.rating",
        "",
        true,
    ),
    extra_row(
        "분류",
        &["Shift+6", "Shift+7", "Shift+8", "Shift+9"],
        "색 라벨 후 다음 사진",
        "cull.color_label",
        "",
        false,
    ),
];

/// Informational rows shown in the Shortcuts Help dialog for non-table keys (Auto-Advance, selection).
static HELP_ONLY: &[Shortcut] = &[
    extra_row("분류", &[], "자동 이동: 별점·표시·라벨 지정 후 다음 사진으로", "", "Caps Lock / Shift+P·X·U·0–9", false),
    extra_row("분류", &[], "전체 선택 · 선택 해제", "", "Ctrl+A / Ctrl+D", false),
];

/// Every shortcut row shown in `group` of the Shortcuts Help dialog (oracle [`TABLE`], [`EXTRA`], and [`HELP_ONLY`]).
pub fn group_rows(group: &str) -> Vec<&'static Shortcut> {
    TABLE.iter().chain(EXTRA.iter()).chain(HELP_ONLY.iter()).filter(|e| e.group == group).collect()
}

/// Key hint text for a key sequence in either [`TABLE`] or [`EXTRA`].
pub fn key_hint(key: &str, platform: Platform) -> Option<String> {
    let entry = TABLE.iter().chain(EXTRA.iter()).find(|e| e.keys.contains(&key))?;
    Some(grainy_i18n::keys(if entry.label.is_empty() { key } else { entry.label }, platform))
}

/// A key sequence of the table in Qt notation, parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    pub key: Key,
    pub command: bool,
    pub shift: bool,
    pub alt: bool,
}

/// Parses `Ctrl+Shift+Z`, `Tab`, `Shift+/`, `\`, `Ctrl+'`. `Ctrl` is Command on macOS.
pub fn parse(sequence: &str) -> Option<Chord> {
    let (mods, name) = match sequence.rfind('+') {
        Some(at) if at + 1 < sequence.len() => (&sequence[..at], &sequence[at + 1..]),
        _ => ("", sequence),
    };
    let mut chord = Chord { key: Key::Escape, command: false, shift: false, alt: false };
    for part in mods.split('+').filter(|p| !p.is_empty()) {
        match part {
            "Ctrl" => chord.command = true,
            "Shift" => chord.shift = true,
            "Alt" => chord.alt = true,
            _ => return None,
        }
    }
    chord.key = match name {
        "\\" => Key::Backslash,
        "/" => Key::Slash,
        "[" => Key::OpenBracket,
        "]" => Key::CloseBracket,
        "'" => Key::Quote,
        other => Key::from_name(other)?,
    };
    Some(chord)
}

fn is_digit_key(key: Key) -> bool {
    matches!(
        key,
        Key::Num0
            | Key::Num1
            | Key::Num2
            | Key::Num3
            | Key::Num4
            | Key::Num5
            | Key::Num6
            | Key::Num7
            | Key::Num8
            | Key::Num9
    )
}

impl Chord {
    fn matches(&self, key: Key, physical_key: Option<Key>, modifiers: Modifiers) -> bool {
        if self.key == Key::Slash && self.shift && !self.command {
            // "?" arrives as Questionmark on most layouts, or as Shift+/.
            let no_cmd = !modifiers.command && !modifiers.ctrl && !modifiers.alt;
            return (key == Key::Questionmark && no_cmd) || (key == Key::Slash && modifiers.shift && no_cmd);
        }
        // Shift+0..9: on real keyboards Shift+1 often arrives as Key::Exclamationmark with physical_key Some(Key::Num1).
        if is_digit_key(self.key) && self.shift && !self.command && !self.alt {
            let shift_only = modifiers.shift && !modifiers.command && !modifiers.ctrl && !modifiers.alt;
            let key_ok = key == self.key
                || physical_key == Some(self.key)
                || (self.key == Key::Num1 && key == Key::Exclamationmark);
            return shift_only && key_ok;
        }
        let extra_ctrl = !self.command && modifiers.ctrl;
        key == self.key
            && !extra_ctrl
            && modifiers.command == self.command
            && modifiers.shift == self.shift
            && modifiers.alt == self.alt
    }
}

fn sorted_bindings() -> &'static [(Chord, &'static Shortcut, &'static str)] {
    static BINDINGS: OnceLock<Vec<(Chord, &'static Shortcut, &'static str)>> = OnceLock::new();
    BINDINGS.get_or_init(|| {
        let mut bindings: Vec<(Chord, &'static Shortcut, &'static str)> = TABLE
            .iter()
            .chain(EXTRA.iter())
            .chain(AUTO_ADVANCE.iter())
            .flat_map(|row| row.keys.iter().filter_map(move |k| parse(k).map(|c| (c, row, *k))))
            .collect();
        // Most specific first (Shift+Tab before Tab, Shift+P before P).
        bindings.sort_by_key(|(c, _, _)| std::cmp::Reverse(u8::from(c.command) + u8::from(c.shift) + u8::from(c.alt)));
        bindings
    })
}

/// The rows of the table whose key was pressed this frame, removed from the input so egui does not also use them.
/// Rows that do not repeat ignore key repeats. Text fields keep their keys: nothing is taken while one has the
/// focus (`safe_shortcut`).
pub fn take_pressed(ctx: &egui::Context) -> Vec<(&'static Shortcut, &'static str)> {
    if ctx.text_edit_focused() {
        return Vec::new();
    }
    let bindings = sorted_bindings();
    let mut found = Vec::new();
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            let Event::Key { key, physical_key, pressed: true, repeat, modifiers, .. } = event else { return true };
            match bindings.iter().find(|(c, _, _)| c.matches(*key, *physical_key, *modifiers)) {
                Some((_, row, sequence)) => {
                    if !*repeat || row.repeat {
                        found.push((*row, *sequence));
                    }
                    false
                }
                None => true,
            }
        });
    });
    found
}

impl AppContext {
    /// The keys of this frame: the shortcut table's rows run their commands, the arrow keys step through the
    /// list. Port of `safe_shortcut` and `ScreenModes.leave` (Esc leaves full screen).
    pub(crate) fn handle_shortcuts(&mut self) {
        let ctx = self.egui.clone();
        if ctx.input(|i| i.key_pressed(Key::Escape))
            && !ctx.text_edit_focused()
            && !egui::Popup::is_any_open(&ctx)
            && self.dialogs.is_empty()
            && crate::commands::settings::leave(self)
        {
            ctx.input_mut(|i| {
                i.events.retain(|e| !matches!(e, Event::Key { key: Key::Escape, pressed: true, .. }));
            });
        }
        if self.modal_open() {
            return;
        }
        if self.mode == Mode::Develop && self.sides && self.expanded.contains(&"basic") && self.doc.current().is_some()
        {
            crate::widgets::basic_keys::route(&ctx);
        }
        for (row, sequence) in take_pressed(&ctx) {
            commands::run(self, row.command, &Invocation::key(sequence));
        }
        // Multi-selection shortcuts (Ctrl/Cmd+A select all, Ctrl/Cmd+D deselect) and arrow navigation.
        if !ctx.text_edit_focused() && !self.doc.is_empty() {
            let row = if self.mode == Mode::Library { self.grid_columns.max(1) as isize } else { 1 };
            let (select_all, deselect, step, shift) = ctx.input(|i| {
                let mut select_all = false;
                let mut deselect = false;
                let mut step = 0isize;
                let mut shift = false;
                for event in &i.events {
                    let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { continue };
                    let cmd_only = modifiers.command && !modifiers.alt && !modifiers.shift;
                    if cmd_only && *key == Key::A {
                        select_all = true;
                    } else if cmd_only && *key == Key::D {
                        deselect = true;
                    } else if !modifiers.command && !modifiers.alt && !modifiers.ctrl && !modifiers.mac_cmd {
                        let delta = match key {
                            Key::ArrowLeft => -1,
                            Key::ArrowRight => 1,
                            Key::ArrowUp => -row,
                            Key::ArrowDown => row,
                            _ => 0,
                        };
                        if delta != 0 {
                            step = delta;
                            shift = modifiers.shift || i.modifiers.shift;
                        }
                    }
                }
                (select_all, deselect, step, shift)
            });
            if select_all {
                self.doc.select_all();
            } else if deselect {
                self.doc.deselect_others();
                self.selection_cursor = Some(self.doc.current_id());
            }
            if step != 0 {
                if shift {
                    if let Some(base) = self.selection_cursor_index() {
                        let target = base.saturating_add_signed(step).min(self.doc.len() - 1);
                        self.doc.select_range(target, false);
                        self.selection_cursor = self.doc.photos().get(target).map(|p| p.id);
                        self.scroll_to_current = true;
                    }
                } else if let Some(current) = self.doc.current_index() {
                    let target = current.saturating_add_signed(step).min(self.doc.len() - 1);
                    self.select_photo(target);
                }
            }
        }
    }
}
