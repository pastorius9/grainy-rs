//! 현상 tools and turns: rotate, the crop and healing tools (luma/app.py `rotate_photo`, `open_tool`).

use super::{photo_open, Command, Invocation};
use crate::context::AppContext;
use crate::panels::Tool;

pub const COMMANDS: &[Command] = &[
    Command { id: "develop.rotate", label: "90° 회전 (왼쪽 · 오른쪽)", enabled: photo_open, run: rotate },
    Command { id: "develop.crop", label: "크롭", enabled: always_develop, run: crop },
    Command { id: "develop.heal", label: "힐링 브러시", enabled: always_develop, run: heal },
    Command {
        id: "develop.toggle_monochrome", label: "흑백 · 컬러 전환", enabled: photo_open, run: toggle_monochrome
    },
];

fn always_develop(_: &AppContext) -> bool {
    true
}

/// `Ctrl+[` turns counter-clockwise, every other way clockwise.
fn rotate(cx: &mut AppContext, invocation: &Invocation) {
    let clockwise =
        invocation.key != Some("Ctrl+[") && invocation.value.as_ref().and_then(|v| v.as_bool()) != Some(false);
    cx.rotate(clockwise);
}

fn crop(cx: &mut AppContext, _: &Invocation) {
    if cx.tool() == Tool::Crop && !crate::tools::crop::is_open(cx) {
        crate::tools::crop::toggle(cx);
    } else {
        cx.open_tool(Tool::Crop);
    }
}

fn heal(cx: &mut AppContext, _: &Invocation) {
    super::healing::heal_shortcut(cx);
}

/// Lightroom Black & White toggle (`V`): switches the current or selected photos between B&W and colour.
fn toggle_monochrome(cx: &mut AppContext, _: &Invocation) {
    let next = !cx.settings().bool("monochrome");
    if cx.doc.multiple_selected() {
        let _ = super::photo_actions::set_monochrome(cx, next);
    } else {
        cx.set_and_commit("monochrome", serde_json::json!(next), "흑백 / 컬러 전환");
    }
}
