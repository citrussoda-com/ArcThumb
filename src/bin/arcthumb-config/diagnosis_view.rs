//! Turn a [`Report`] into the rows of the diagnosis tab, each with the
//! repair its button offers. Every text comes from the `Texts` global in
//! `main.slint`, so it is translated like the rest of the window.

use std::path::{Path, PathBuf};

use slint::SharedString;

use crate::apply::ApplyAction;
use crate::diagnosis::{Conflict, Owner, Registration, Report, WindowsThumbnails};
use crate::file_check;
use crate::ui::{DiagnosisRow, Texts};

/// What a row's button does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fix {
    Shell(Vec<ApplyAction>),
    ShowThumbnails,
    Unblock(PathBuf),
}

pub struct Row {
    pub view: DiagnosisRow,
    pub fix: Option<Fix>,
}

fn row(title: SharedString, detail: SharedString, problem: bool) -> Row {
    Row {
        view: DiagnosisRow {
            title,
            detail,
            problem,
            button: SharedString::default(),
        },
        fix: None,
    }
}

impl Row {
    fn with_fix(mut self, button: SharedString, fix: Fix) -> Self {
        self.view.button = button;
        self.fix = Some(fix);
        self
    }
}

pub fn overview(report: &Report, t: &Texts) -> Vec<Row> {
    vec![
        provider_row(report, t),
        thumbnails_row(report, t),
        preview_row(report, t),
        windows_row(report, t),
    ]
}

/// Rows for one file. General problems are listed only if there are any.
pub fn for_file(report: &Report, path: &Path, blocked: bool, t: &Texts) -> Vec<Row> {
    let ext = file_check::dotted_extension(path);
    let mut rows: Vec<Row> = [provider_row(report, t), windows_row(report, t)]
        .into_iter()
        .filter(|r| r.view.problem)
        .collect();

    let Some(file_type) = report.file_type(&ext) else {
        let shown = if ext.is_empty() { "-" } else { &ext };
        rows.push(row(
            t.get_diag_thumbnails(),
            t.invoke_diag_unsupported(shown.into()),
            true,
        ));
        return rows;
    };

    let used = || t.invoke_diag_used(file_type.ext.into());
    rows.push(match &file_type.thumbnail {
        Owner::ArcThumb => row(t.get_diag_thumbnails(), used(), false),
        Owner::Nobody => row(
            t.get_diag_thumbnails(),
            t.invoke_diag_type_off(file_type.ext.into()),
            true,
        )
        .with_fix(
            t.get_diag_turn_on(),
            Fix::Shell(vec![ApplyAction::RegisterExtension(file_type.ext)]),
        ),
        Owner::Other { .. } => conflict_row(
            t.get_diag_thumbnails(),
            &only(report.thumbnail_conflicts(), file_type.ext),
            t,
        ),
    });

    let preview = if report.preview.is_none() || report.preview_is_broken() {
        preview_row(report, t)
    } else if blocked {
        row(t.get_diag_preview(), t.get_diag_blocked(), true)
            .with_fix(t.get_diag_unblock(), Fix::Unblock(path.to_path_buf()))
    } else {
        match &file_type.preview {
            Owner::ArcThumb => row(t.get_diag_preview(), used(), false),
            // The thumbnail row already says that the type is off.
            Owner::Nobody => return rows,
            Owner::Other { .. } => {
                let conflicts = only(report.preview_conflicts(), file_type.ext);
                if conflicts.is_empty() {
                    return rows;
                }
                conflict_row(t.get_diag_preview(), &conflicts, t)
            }
        }
    };
    rows.push(preview);
    rows
}

/// Text under the Files tab's grid, and the types it is about: those
/// that are unticked because another program holds them.
pub fn types_in_use(report: &Report, t: &Texts) -> (SharedString, Vec<&'static str>) {
    let conflicts: Vec<Conflict> = report
        .thumbnail_conflicts()
        .into_iter()
        .filter(|c| !c.overrides_us)
        .collect();
    let exts = conflicts.iter().flat_map(|c| c.exts.clone()).collect();
    (conflict_text(&conflicts, t), exts)
}

fn provider_row(report: &Report, t: &Texts) -> Row {
    let title = t.get_diag_core();
    let detail = match &report.provider {
        Registration::Ok(_) => return row(title, t.get_diag_registered(), false),
        Registration::Missing => t.get_diag_not_registered(),
        Registration::DllGone(path) => t.invoke_diag_dll_gone(path.to_string_lossy()[..].into()),
    };
    row(title, detail, true).with_fix(
        t.get_diag_register(),
        Fix::Shell(vec![ApplyAction::RegisterProvider]),
    )
}

fn thumbnails_row(report: &Report, t: &Texts) -> Row {
    let title = t.get_diag_thumbnails();
    let conflicts = report.thumbnail_conflicts();
    if !conflicts.is_empty() {
        return conflict_row(title, &conflicts, t);
    }
    match report.enabled_count() {
        0 => row(title, t.get_diag_all_off(), true),
        n => row(title, t.invoke_diag_all_used(n as i32), false),
    }
}

fn preview_row(report: &Report, t: &Texts) -> Row {
    let title = t.get_diag_preview();
    if report.preview.is_none() {
        return row(title, t.get_diag_preview_off(), false);
    }
    // Conflicts and a broken registration are mended by the same step,
    // so the broken registration, which stops every type, goes first.
    if report.preview_is_broken() {
        return row(title, t.get_diag_preview_broken(), true).with_fix(
            t.get_diag_register(),
            Fix::Shell(vec![ApplyAction::EnablePreview]),
        );
    }
    let conflicts = report.preview_conflicts();
    if conflicts.is_empty() {
        return row(title, t.get_diag_registered(), false);
    }
    let mut row = conflict_row(title, &conflicts, t);
    if row.fix.is_some() {
        row.fix = Some(Fix::Shell(vec![ApplyAction::EnablePreview]));
    }
    row
}

fn windows_row(report: &Report, t: &Texts) -> Row {
    let title = t.get_diag_windows();
    match report.windows {
        WindowsThumbnails::On => row(title, t.get_diag_windows_ok(), false),
        WindowsThumbnails::OffByPolicy => row(title, t.get_diag_windows_policy(), true),
        WindowsThumbnails::Off => row(title, t.get_diag_windows_icons_only(), true)
            .with_fix(t.get_diag_show_thumbnails(), Fix::ShowThumbnails),
    }
}

/// The button takes over every type that can be taken over.
fn conflict_row(title: SharedString, conflicts: &[Conflict], t: &Texts) -> Row {
    let actions: Vec<ApplyAction> = conflicts
        .iter()
        .filter(|c| !c.overrides_us)
        .flat_map(|c| &c.exts)
        .map(|&ext| ApplyAction::RegisterExtension(ext))
        .collect();
    let row = row(title, conflict_text(conflicts, t), true);
    if actions.is_empty() {
        row
    } else {
        row.with_fix(t.get_diag_switch(), Fix::Shell(actions))
    }
}

fn conflict_text(conflicts: &[Conflict], t: &Texts) -> SharedString {
    let lines: Vec<String> = conflicts
        .iter()
        .map(|c| {
            let exts = SharedString::from(c.exts.join(", "));
            let program = match &c.program {
                Some(name) => name.into(),
                None => t.get_diag_unknown_program(),
            };
            if c.overrides_us {
                t.invoke_diag_overridden(exts, program).into()
            } else {
                t.invoke_diag_in_use(exts, program).into()
            }
        })
        .collect();
    lines.join("\n").into()
}

fn only(conflicts: Vec<Conflict>, ext: &'static str) -> Vec<Conflict> {
    conflicts
        .into_iter()
        .filter(|c| c.exts.contains(&ext))
        .map(|c| Conflict {
            exts: vec![ext],
            ..c
        })
        .collect()
}
