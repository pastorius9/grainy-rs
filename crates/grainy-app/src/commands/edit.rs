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
    let id = cx.doc.current_id();
    let sync = super::sync::capture_deferred_sync(cx, id);
    match cx.doc.reset_open() {
        Ok(crate::document::ResetOutcome::Waiting) => {
            cx.doc.set_deferred_sync(id, sync);
            waiting_reset_status(cx, "보정 변경", &[], 1, &[]);
        }
        Ok(_) => {}
        Err(message) => cx.set_status(message),
    }
}

/// Resets one slider control on the open photo (e.g. exposure double-click), capturing the
/// request-time Auto Sync scope if the reset has to wait for an older DNG's original file.
pub(crate) fn reset_open_slider(cx: &mut AppContext, slider: crate::state::SliderReset, label: &str) {
    let id = cx.doc.current_id();
    let sync = super::sync::capture_deferred_sync(cx, id);
    match cx.doc.reset_open_slider(slider, label) {
        Ok(crate::document::ResetOutcome::Waiting) => {
            cx.doc.set_deferred_sync(id, sync);
            waiting_reset_status(cx, label, &[], 1, &[]);
        }
        Ok(_) => {}
        Err(message) => cx.set_status(message),
    }
}

/// Shows an immediate status message while one or more RAW resets wait for original file headers.
/// Waiting photos are never counted as changed until they actually change.
pub(crate) fn waiting_reset_status(
    cx: &mut AppContext,
    label: &str,
    changed: &[u64],
    waiting: usize,
    errors: &[String],
) {
    if waiting == 0 {
        return;
    }
    let w = crate::dialogs::dust::thousands(waiting);
    let mut status = if changed.is_empty() {
        if waiting == 1 {
            tr("원본 파일을 확인한 뒤 초기화합니다.")
        } else {
            tr_with("{0}장의 원본 파일을 확인한 뒤 초기화합니다.", &[&w])
        }
    } else {
        let lbl = tr(label);
        let c = crate::dialogs::dust::thousands(changed.len());
        match (changed.len(), waiting) {
            (1, 1) => tr_with("{0} · 1장 변경 · 1장 원본 확인 대기 중", &[&lbl]),
            (1, _) => tr_with("{0} · 1장 변경 · {1}장 원본 확인 대기 중", &[&lbl, &w]),
            (_, 1) => tr_with("{0} · {1}장 변경 · 1장 원본 확인 대기 중", &[&lbl, &c]),
            (_, _) => tr_with("{0} · {1}장 변경 · {2}장 원본 확인 대기 중", &[&lbl, &c, &w]),
        }
    };
    if !errors.is_empty() {
        append_error_clause(&mut status, errors);
    }
    cx.status = status;
    keep_batch_notice(cx);
}

fn append_error_clause(status: &mut String, errors: &[String]) {
    let first = tr(errors[0].as_str());
    let clause = if errors.len() == 1 {
        tr_with("오류: {0}", &[&first])
    } else {
        let count = crate::dialogs::dust::thousands(errors.len());
        tr_with("오류 {0}장 ({1})", &[&count, &first])
    };
    if !status.is_empty() {
        status.push_str(" · ");
    }
    status.push_str(&clause);
}

/// Shows the final status line when a deferred reset batch finishes, times out, or hits errors.
pub(crate) fn finish_reset_report(cx: &mut AppContext, report: crate::document::ResetBatchReport) {
    let has_failures = report.timed_out > 0
        || report.not_started > 0
        || report.missing > 0
        || report.unreadable > 0
        || report.cancelled_external > 0
        || !report.errors.is_empty();
    if !has_failures {
        if report.changed.is_empty() && report.finished == 0 {
            return;
        }
        batch_status(cx, &report.label, &report.changed);
        keep_batch_notice(cx);
        return;
    }
    if report.changed.is_empty() {
        if report.timed_out > 0
            && report.not_started == 0
            && report.missing == 0
            && report.unreadable == 0
            && report.cancelled_external == 0
            && report.errors.is_empty()
        {
            cx.status = if report.timed_out == 1 {
                tr("원본 파일이 응답하지 않아 초기화하지 못했습니다.")
            } else {
                let count = crate::dialogs::dust::thousands(report.timed_out);
                tr_with("{0}장의 원본 파일이 응답하지 않아 초기화하지 못했습니다.", &[&count])
            };
            keep_batch_notice(cx);
            return;
        }
        if report.not_started > 0
            && report.timed_out == 0
            && report.missing == 0
            && report.unreadable == 0
            && report.cancelled_external == 0
            && report.errors.is_empty()
        {
            cx.status = if report.not_started == 1 {
                tr("다른 원본 파일이 응답하지 않아 초기화하지 못했습니다.")
            } else {
                let count = crate::dialogs::dust::thousands(report.not_started);
                tr_with("다른 원본 파일이 응답하지 않아 {0}장을 초기화하지 못했습니다.", &[&count])
            };
            keep_batch_notice(cx);
            return;
        }
        if report.missing == 1
            && report.timed_out == 0
            && report.not_started == 0
            && report.unreadable == 0
            && report.cancelled_external == 0
            && report.errors.is_empty()
        {
            cx.status = tr(crate::document::catalog::origin::unavailable_message(
                crate::document::catalog::origin::DngKind::Missing,
            ));
            keep_batch_notice(cx);
            return;
        }
        if report.unreadable == 1
            && report.timed_out == 0
            && report.not_started == 0
            && report.missing == 0
            && report.cancelled_external == 0
            && report.errors.is_empty()
        {
            cx.status = tr(crate::document::catalog::origin::unavailable_message(
                crate::document::catalog::origin::DngKind::Unreadable,
            ));
            keep_batch_notice(cx);
            return;
        }
        if report.cancelled_external > 0
            && report.timed_out == 0
            && report.not_started == 0
            && report.missing == 0
            && report.unreadable == 0
            && report.errors.is_empty()
        {
            cx.status = if report.cancelled_external == 1 {
                tr("파일이나 메타데이터가 변경되어 대기 중인 초기화를 취소했습니다.")
            } else {
                let count = crate::dialogs::dust::thousands(report.cancelled_external);
                tr_with("파일이나 메타데이터가 변경되어 대기 중인 초기화 {0}건을 취소했습니다.", &[&count])
            };
            keep_batch_notice(cx);
            return;
        }
        if report.errors.len() == 1
            && report.timed_out == 0
            && report.not_started == 0
            && report.missing == 0
            && report.unreadable == 0
            && report.cancelled_external == 0
        {
            cx.status = tr_with("처리하지 못했습니다: {0}", &[&tr(&report.errors[0])]);
            keep_batch_notice(cx);
            return;
        }
    }
    batch_status(cx, &report.label, &report.changed);
    let mut parts = Vec::new();
    if report.timed_out > 0 {
        let n = crate::dialogs::dust::thousands(report.timed_out);
        parts.push(tr_with("응답 없음 {0}장", &[&n]));
    }
    if report.not_started > 0 {
        let n = crate::dialogs::dust::thousands(report.not_started);
        parts.push(tr_with("확인하지 못함 {0}장", &[&n]));
    }
    if report.missing > 0 {
        let n = crate::dialogs::dust::thousands(report.missing);
        parts.push(tr_with("원본 없음 {0}장", &[&n]));
    }
    if report.unreadable > 0 {
        let n = crate::dialogs::dust::thousands(report.unreadable);
        parts.push(tr_with("읽기 실패 {0}장", &[&n]));
    }
    if report.cancelled_external > 0 {
        let n = crate::dialogs::dust::thousands(report.cancelled_external);
        parts.push(tr_with("취소됨 {0}장", &[&n]));
    }
    let mut status = cx.status().to_owned();
    for part in parts {
        status.push_str(" · ");
        status.push_str(&part);
    }
    if !report.errors.is_empty() {
        append_error_clause(&mut status, &report.errors);
    }
    cx.status = status;
    keep_batch_notice(cx);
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
