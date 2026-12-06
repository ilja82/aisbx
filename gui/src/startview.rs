//! The Start options page: what a sandbox starts with, under core's headings, each option's
//! switch at the right edge, and *Run sandbox* as the primary button. Core decides the rows and
//! what each click does; nothing here reads a file or calls sbx.

use aisbx_core::app::startview::{self, Row};
use aisbx_core::app::{App, Screen};
use aisbx_core::input::KeyCode;
use eframe::egui;

use crate::form::{Look, Rows};
use crate::page;
use crate::skills::{groups, hand, row_item};

/// Draw the view; a click on a switch or a button is the key core's row takes.
pub fn show(ui: &mut egui::Ui, app: &mut App) {
    let Screen::StartOptions(view) = &app.screen else {
        return;
    };
    let view_app: &App = app;
    let rows = view_app.start_view_rows();
    let focus = view.focus.min(rows.len().saturating_sub(1));
    let mut list = Rows::new(ui, "start-options", focus);
    let label = view_app.sandbox_label(&view.sandbox);
    let title = format!("{} · {label}", startview::TITLE);
    let subtitle = format!(
        "What {label} starts with. Each switch goes through its own screen; a change that \
         rebuilds the sandbox asks first."
    );
    let run = rows.iter().position(|r| r.row == Row::Run);
    let close = rows.iter().position(|r| r.row == Row::Close);
    let headings = (rows.iter())
        .map(|r| r.heading.map(|h| (h.to_string(), String::new())))
        .collect();
    let groups = groups(headings);
    let mut asked = None;

    page::bar(ui, "start-options", |ui| {
        let mut buttons = Vec::new();
        if run.is_some_and(|i| rows[i].enabled) {
            buttons.push((startview::RUN, run, false));
        }
        buttons.push((startview::CLOSE, close, false));
        list.buttons(ui, &buttons);
    });
    page::body(ui, "start-options", &title, &subtitle, |ui| {
        for ((heading, gloss), items) in &groups {
            page::heading(ui, heading, gloss);
            page::group(ui, |ui| {
                for (n, i) in items.iter().enumerate() {
                    let row = &rows[*i];
                    let meta = row.why_not.clone().unwrap_or_else(|| row.meta.clone());
                    let actions = actions(&row.row);
                    let mut notes = vec![row.hint.clone()];
                    notes.extend(row.why_not.clone());
                    let got = row_item(
                        ui,
                        &list,
                        (*i, n),
                        (&row.label, &meta),
                        row.on,
                        &actions,
                        &notes,
                    );
                    asked = asked.or(got);
                }
            });
        }
    });
    hand(app, asked, list.clicked);
}

/// A row's button: the link or the folder it sets, pressed as ↵ on it.
fn actions(row: &Row) -> Vec<(&'static str, KeyCode, Look)> {
    match row {
        Row::StartDir | Row::Open(_) | Row::Unread(_) => {
            vec![("Open…", KeyCode::Enter, Look::Plain)]
        }
        Row::Recent(_) => vec![("Use", KeyCode::Enter, Look::Plain)],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_links_and_folders_have_a_button() {
        assert_eq!(actions(&Row::Recent(None))[0].0, "Use");
        assert_eq!(actions(&Row::StartDir)[0].0, "Open…");
        let unread = Row::Unread(startview::Target::Folders);
        assert_eq!(actions(&unread)[0].0, "Open…");
        assert!(actions(&Row::Kit(0)).is_empty() && actions(&Row::Run).is_empty());
    }
}
