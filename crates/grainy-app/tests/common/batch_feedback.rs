//! Narrow status-only exception for the Python edit-command scripts. Each script still
//! compares its catalog checkpoints against the unmodified Python rows.
use grainy_app::context::AppContext;
use grainy_core::Settings;

pub struct Before(Vec<(u64, Settings)>);

impl Before {
    pub fn capture(cx: &AppContext) -> Self {
        Self(cx.doc.photos().iter().map(|p| (p.id, cx.doc.stored_settings_of(p.id).unwrap())).collect())
    }

    pub fn rs_batch_feedback(&self, cx: &AppContext, action: &str, legacy: &str) -> String {
        let changed: Vec<_> = self
            .0
            .iter()
            .filter(|(id, before)| !grainy_app::state::settings_eq(before, &cx.doc.stored_settings_of(*id).unwrap()))
            .map(|(id, _)| *id)
            .collect();
        let count = changed.len();
        let selected = cx.doc.selected_indices().len();
        let other = changed.iter().any(|id| *id != cx.doc.current_id());
        const ADVICE: &str = " · 실행 취소는 열린 사진에만 적용됩니다. 다른 사진은 각 사진의 보정 기록에서 복원하세요.";
        let label = match action {
            "paste" => {
                assert_eq!(legacy, format!("{selected}장에 보정값을 적용했습니다."));
                "보정 붙여넣기"
            }
            "sync" => {
                let peers =
                    cx.doc.selected_indices().iter().filter(|i| cx.doc.photos()[**i].id != cx.doc.current_id()).count();
                assert_eq!(legacy, format!("{peers}장에 선택한 보정 항목을 동기화했습니다."));
                "보정 동기화"
            }
            "rotate_left" | "rotate_right" | "flip" | "flip_vertical" | "mono" | "reset" | "reset_selected" => {
                assert_eq!(
                    legacy,
                    format!("{selected}장의 사진에 적용했습니다. 사진별 실행 취소로 되돌릴 수 있습니다.")
                );
                match action {
                    "rotate_left" | "rotate_right" => "사진 회전",
                    "flip" | "flip_vertical" => "사진 반전",
                    "mono" => "흑백 / 컬러 전환",
                    _ => "보정 초기화",
                }
            }
            "border_crop" if other => {
                assert_eq!(
                    legacy,
                    format!("스캔 테두리: {count}장 자름 · {}장은 테두리를 찾지 못함", selected - count)
                );
                // The whole Python result stays, followed by the Undo advice.
                return format!("{legacy}{ADVICE}");
            }
            "previous" | "camera" | "auto_tone" | "auto_color" | "auto_white" | "match_exposure"
            | "invert_negatives" | "invert_roll" | "update_process"
                if other =>
            {
                let (label, suffix) = legacy.split_once(" · ").expect("Python batch completion");
                assert_eq!(suffix, format!("{count}장 변경"));
                label
            }
            _ => return legacy.to_owned(),
        };
        let mut message = format!("{label} · {count}장 변경");
        if other {
            message.push_str(ADVICE);
        }
        message
    }
}
