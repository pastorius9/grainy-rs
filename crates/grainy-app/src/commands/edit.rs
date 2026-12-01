//! 편집: undo, redo, copy and paste of edits, reset (luma/app.py `undo`, `redo`, `copy_edits`, `paste_edits`,
//! `reset_edits`).

use super::{photo_open, Command, Invocation};
use crate::context::AppContext;
use crate::text::{tr, tr_with};

pub const COMMANDS: &[Command] = &[
    Command { id: "develop.undo", label: "실행 취소", enabled: photo_open, run: undo },
    Command { id: "develop.redo", label: "다시 실행", enabled: photo_open, run: redo },
    Command { id: "develop.copy_edits", label: "보정 복사", enabled: photo_open, run: copy },
    Command { id: "develop.paste_edits", label: "보정 붙여넣기", enabled: photo_open, run: paste },
    Command { id: "develop.reset", label: "보정 초기화", enabled: photo_open, run: reset },
];

fn undo(cx: &mut AppContext, _: &Invocation) {
    cx.doc.edit_mut().undo();
    cx.before = false;
}

fn redo(cx: &mut AppContext, _: &Invocation) {
    cx.doc.edit_mut().redo();
    cx.before = false;
}

/// Port of `copy_edits`.
fn copy(cx: &mut AppContext, _: &Invocation) {
    if cx.doc.copy() {
        cx.status = tr("현재 보정값을 복사했습니다.");
    }
}

/// Port of `paste_edits` for the selected photos (`sync::paste`: the copy set of 복사·동기화 항목).
fn paste(cx: &mut AppContext, _: &Invocation) {
    super::sync::paste(cx);
}

/// Port of `reset_edits` (without its confirmation).
fn reset(cx: &mut AppContext, _: &Invocation) {
    if let Err(message) = cx.doc.reset_open() {
        cx.set_status(message);
    }
}

#[derive(Default)]
struct BatchNotice {
    message: String,
    until: Option<std::time::Instant>,
}

pub(crate) fn reading_batch_notice(cx: &AppContext) -> bool {
    cx.state_ref::<BatchNotice>().is_some_and(|notice| {
        notice.message == cx.status() && notice.until.is_some_and(|until| std::time::Instant::now() < until)
    })
}

pub(crate) fn keep_batch_notice(cx: &mut AppContext) {
    let message = cx.status().to_owned();
    *cx.state::<BatchNotice>() =
        BatchNotice { message, until: Some(std::time::Instant::now() + std::time::Duration::from_secs(12)) };
}

/// Report the actual writes. Loose files and read-only libraries keep per-photo Undo in memory.
pub(crate) fn batch_status(cx: &mut AppContext, label: &str, changed: &[u64]) {
    let recovery = recovery(cx);
    batch_status_with(cx, label, changed, recovery);
}

/// Report a command's own result, with the Undo advice when another photo changed.
pub(crate) fn batch_result(cx: &mut AppContext, result: String, changed: &[u64]) {
    let recovery = recovery(cx);
    batch_message(cx, result, changed, recovery);
}

fn recovery(cx: &AppContext) -> &'static str {
    if cx.doc.library_folder().is_some() {
        "다른 사진은 각 사진의 보정 기록에서 복원하세요."
    } else {
        "다른 사진은 한 장씩 열어 실행 취소하세요."
    }
}

pub(crate) fn batch_status_with(cx: &mut AppContext, label: &str, changed: &[u64], recovery: &str) {
    let count = crate::dialogs::dust::thousands(changed.len());
    let status = if changed.len() == 1 {
        tr_with("{0} · 1장 변경", &[&tr(label)])
    } else {
        tr_with("{0} · {1}장 변경", &[&tr(label), &count])
    };
    batch_message(cx, status, changed, recovery);
}

fn batch_message(cx: &mut AppContext, mut status: String, changed: &[u64], recovery: &str) {
    if changed.iter().any(|id| *id != cx.doc.current_id()) {
        status.push_str(" · ");
        status.push_str(&tr("실행 취소는 열린 사진에만 적용됩니다."));
        status.push(' ');
        status.push_str(&tr(recovery));
        cx.status = status;
        keep_batch_notice(cx);
    } else {
        cx.status = status;
    }
}

/// These commands historically write each photo independently. If a later fit or write
/// fails, report the edits that already have an undo step along with the error.
pub(super) fn edit_each(
    cx: &mut AppContext,
    ids: &[u64],
    label: &str,
    make: impl Fn(&AppContext, u64, grainy_core::Settings) -> Result<grainy_core::Settings, String>,
) -> Result<(), String> {
    let mut changed = Vec::new();
    for &id in ids {
        let value = cx.doc.stored_settings_of(id).and_then(|own| make(cx, id, own));
        match value.and_then(|v| cx.doc.edit_photos_changed(&[id], &[v], label)) {
            Ok(ids) => changed.extend(ids),
            Err(error) => {
                if changed.is_empty() {
                    return Err(error);
                }
                batch_status(cx, label, &changed);
                return Err(format!("{} · {}", tr(&error), cx.status()));
            }
        }
    }
    batch_status(cx, label, &changed);
    Ok(())
}
