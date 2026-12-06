//! The Start options view: core's rows under their headings, each option's switch at the right,
//! and *Run sandbox* first on the button line.

use super::*;
use crate::app::startview::{self, Row};

pub(in crate::ui) fn render(frame: &mut Frame, app: &App, area: Rect) -> Hits {
    let Screen::StartOptions(view) = &app.screen else {
        return Hits::new();
    };
    let rows = app.start_view_rows();
    let focus = view.focus.min(rows.len().saturating_sub(1));
    let label = app.sandbox_label(&view.sandbox);
    let title = format!("{} · {label}", startview::TITLE);

    let mut out = Lines::new(area);
    out.para(format!(
        "What {label} starts with. Each switch goes through its own screen; a change that \
         rebuilds the sandbox asks first."
    ));
    let mut section = None;
    let mut buttons: Vec<(&str, bool, Look, usize)> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let Some(heading) = row.heading else {
            let look = match (&row.row, row.enabled) {
                (_, false) => Look::Inert,
                (Row::Run, true) => Look::Primary,
                _ => Look::Plain,
            };
            let text = match row.row {
                Row::Run => startview::RUN,
                _ => startview::CLOSE,
            };
            buttons.push((text, focus == i, look, i));
            continue;
        };
        if section != Some(heading) {
            out.blank();
            heading_line(&mut out, heading, "");
            section = Some(heading);
        }
        let meta = match (&row.why_not, &row.row) {
            (Some(why), _) => why.clone(),
            (None, Row::Open(target)) => format!("key {}", target.key()),
            (None, _) => row.meta.clone(),
        };
        out.row(
            switch_row(out.width as usize, &row.label, &meta, row.on),
            focus == i,
            i,
        );
        let mut notes = vec![row.hint.clone()];
        notes.extend(row.why_not.clone());
        out.explain_lines(focus == i, row.label.clone(), &notes);
    }
    framed(frame, area, &title, out, &buttons)
}
