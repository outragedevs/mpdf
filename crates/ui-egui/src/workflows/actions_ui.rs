//! Action Wizard: the actions (PdfCraft's and your own), running one over files in the
//! background, and creating or editing an action's steps. Your actions are remembered.

use std::sync::{Arc, Mutex};

use egui::{Align, Layout};
use pdfcraft_engine::actions::{Action, Step, builtin};

use crate::theme::{self, Tokens};
use crate::{PdfCraftApp, widgets};

/// The Action Wizard's state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wizard {
    /// The selected action, by name.
    pub selected: Option<String>,
    /// The action being created or edited (and the name it had).
    pub editing: Option<(Option<String>, Action)>,
    /// The step the "Add" menu adds.
    pub add: usize,
    /// What the steps of the last run said about each file ("file: step: note"), shown in the
    /// wizard until the next run: the toast only counts them.
    pub notes: Vec<String>,
}

/// Progress of a run: files done, total, and the summary once finished.
#[derive(Default)]
pub struct RunProgress {
    pub done: usize,
    pub total: usize,
    pub message: Option<String>,
    /// The run's notes, for [`Wizard::notes`].
    pub notes: Vec<String>,
}

/// Normalize a path for collision checks even when the file itself does not currently exist
/// (by canonicalizing its existing parent directory when possible).
fn normalize_path(path: &std::path::Path) -> std::path::PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let parent_dir = if parent.as_os_str().is_empty() { std::path::Path::new(".") } else { parent };
        if let Ok(canon_parent) = std::fs::canonicalize(parent_dir) {
            return canon_parent.join(name);
        }
    }
    path.to_path_buf()
}

/// Whether `candidate` refers to the same destination as a reserved input path. Compares parent
/// directories and treats file names case-insensitively so Windows/macOS runs never write a
/// result onto a missing later input path.
fn same_reserved_path(candidate: &std::path::Path, reserved: &std::path::Path) -> bool {
    if candidate == reserved {
        return true;
    }
    let (Some(cp), Some(rp)) = (candidate.parent(), reserved.parent()) else {
        return false;
    };
    let (Some(cn), Some(rn)) = (candidate.file_name(), reserved.file_name()) else {
        return false;
    };
    let same_parent = if cfg!(any(target_os = "windows", target_os = "macos")) {
        cp.to_string_lossy().eq_ignore_ascii_case(&rp.to_string_lossy())
    } else {
        cp == rp
    };
    same_parent && cn.to_string_lossy().to_lowercase() == rn.to_string_lossy().to_lowercase()
}

/// Keep each desktop result, including when input basenames repeat or an earlier run already
/// used the name. Paths in `reserved` (the batch's input files) are always skipped even if a
/// file disappeared after selection, so an earlier result can never be written onto a later
/// input path and re-processed. The search is bounded and never falls back to an occupied
/// destination.
fn write_result(dir: &std::path::Path, name: &str, bytes: &[u8], reserved: &[std::path::PathBuf]) -> std::io::Result<std::path::PathBuf> {
    use std::io::{Error, ErrorKind};
    let source = std::path::Path::new(name);
    let filename = source.file_name().ok_or_else(|| Error::from(ErrorKind::InvalidInput))?;
    let stem = source.file_stem().unwrap_or(filename).to_string_lossy();
    let canon_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    for number in 1..=10_000 {
        let path = if number == 1 {
            dir.join(filename)
        } else {
            let suffix = match source.extension() {
                Some(ext) => format!("{stem} ({number}).{}", ext.to_string_lossy()),
                None => format!("{stem} ({number})"),
            };
            dir.join(suffix)
        };
        let candidate = canon_dir.join(path.file_name().unwrap_or(filename));
        if reserved.iter().any(|r| same_reserved_path(&candidate, r)) {
            continue;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(_) => continue,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                crate::editing::write_atomically(&path.to_string_lossy(), bytes)?;
                return Ok(path);
            }
            Err(e) => return Err(e),
        }
    }
    Err(Error::from(ErrorKind::AlreadyExists))
}

/// One input to the Action Wizard: in-memory bytes or a file path read lazily one file at a time
/// on the worker thread so large multi-file runs do not load every PDF into RAM up front.
enum ActionInput {
    Bytes(String, Vec<u8>),
    Path(String, std::path::PathBuf),
}

impl ActionInput {
    fn read(self) -> Result<(String, Vec<u8>), (String, String)> {
        match self {
            Self::Bytes(name, bytes) => Ok((name, bytes)),
            Self::Path(name, path) => match std::fs::read(&path) {
                Ok(bytes) => Ok((name, bytes)),
                Err(e) => Err((name, e.to_string())),
            },
        }
    }
}

impl PdfCraftApp {
    /// Built-in actions, then the user's.
    pub fn all_actions(&self) -> Vec<Action> {
        let mut v = builtin();
        v.extend(self.custom_actions.iter().cloned());
        v
    }

    /// Run `action` on files on disk, reading one file at a time on the worker thread and writing
    /// the results into the chosen folder.
    pub fn run_action_on_paths(&mut self, action: Action, paths: Vec<std::path::PathBuf>) {
        let inputs: Vec<ActionInput> = paths
            .into_iter()
            .map(|p| {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                ActionInput::Path(name, p)
            })
            .collect();
        self.run_action_inputs(action, inputs);
    }

    /// Run `action` on files, writing the results into a folder the user picks (the export
    /// folder override in tests), in the background.
    pub fn run_action_on(&mut self, action: Action, files: Vec<(String, Vec<u8>)>) {
        let inputs = files.into_iter().map(|(name, bytes)| ActionInput::Bytes(name, bytes)).collect();
        self.run_action_inputs(action, inputs);
    }

    fn run_action_inputs(&mut self, action: Action, inputs: Vec<ActionInput>) {
        if inputs.is_empty() {
            return;
        }
        if self.action_run.is_some() {
            self.notify_tr("An action is already running");
            return;
        }
        match self.export_dir_override.clone() {
            Some(d) => self.run_action_into(action, inputs, d.into()),
            None => {
                let dialog = rfd::AsyncFileDialog::new().set_title(tl!("Choose a folder for the results").to_string());
                self.ask_one(crate::pickers::Ask::Folder(dialog), None, move |app, dir| app.run_action_into(action, inputs, dir));
            }
        }
    }

    /// [`Self::run_action_inputs`] once the folder for the results is known.
    fn run_action_into(&mut self, action: Action, inputs: Vec<ActionInput>, dir: std::path::PathBuf) {
        // Another run may have started while the folder picker was open.
        if self.action_run.is_some() {
            self.notify_tr("An action is already running");
            return;
        }
        self.wizard.notes.clear();
        let progress = Arc::new(Mutex::new(RunProgress { total: inputs.len(), ..Default::default() }));
        let p = progress.clone();
        // The summary is written on the worker thread: draw it in the UI's language.
        let lang = crate::i18n::current();
        // Each file runs in its own session; it keeps this one's JavaScript preference.
        let javascript = self.session.javascript();
        let work = move || {
            crate::i18n::set_current(lang);
            let reserved: Vec<std::path::PathBuf> = inputs
                .iter()
                .filter_map(|input| match input {
                    ActionInput::Path(_, path) => Some(normalize_path(path)),
                    ActionInput::Bytes(_, _) => None,
                })
                .collect();
            let (mut ok, mut failed, mut notes, mut warned) = (0, Vec::new(), Vec::new(), 0usize);
            for (i, input) in inputs.into_iter().enumerate() {
                if let Ok(mut s) = p.lock() {
                    s.done = i;
                }
                let (name, bytes) = match input.read() {
                    Ok(pair) => pair,
                    Err((name, e)) => {
                        failed.push(format!("{name}: {e}"));
                        continue;
                    }
                };
                let r = pdfcraft_engine::actions::run_on(&action, &name, Arc::new(bytes), javascript, |_, _| {}).and_then(|r| {
                    // The notes name the file written (numbered when the name was taken).
                    let written = write_result(&dir, &name, &r.bytes, &reserved)
                        .map_err(|e| e.to_string())?
                        .file_name()
                        .map_or_else(|| name.clone(), |n| n.to_string_lossy().into_owned());
                    // What a step had to say about this file during the run (form fields a flatten
                    // left, say): a later step may have changed that, so it is a step's note, not a
                    // claim about the file written.
                    notes
                        .extend(r.notices.iter().map(|(step, n)| format!("{written}: {}: {}", tl!(step.label()), crate::editing::notice_message(n))));
                    warned += usize::from(!r.notices.is_empty());
                    Ok(())
                });
                match r {
                    Ok(()) => ok += 1,
                    Err(e) => failed.push(format!("{name}: {}", e)),
                }
            }
            let done =
                if ok == 1 { crate::i18n::fmt(tl!("1 file done"), &[]) } else { crate::i18n::fmt(tl!("{n} files done"), &[("n", &ok.to_string())]) };
            let mut msg = format!("{}: {done}", action.name);
            if !failed.is_empty() {
                msg.push_str(&crate::i18n::fmt(tl!("; failed: {list}"), &[("list", &failed.join("; "))]));
            }
            // Steps mPDF no longer has ran on none of the files: say so, or the result reads as
            // if the action had done all it once did.
            let skipped: Vec<&str> = action.skipped().into_iter().map(|name| tl!(name)).collect();
            if !skipped.is_empty() {
                msg.push_str(&crate::i18n::fmt(tl!("; skipped: {list}"), &[("list", &skipped.join(", "))]));
            }
            match warned {
                0 => {}
                1 => msg.push_str(tl!("; 1 file had warnings (see the Action Wizard)")),
                n => msg.push_str(&crate::i18n::fmt(tl!("; {n} files had warnings (see the Action Wizard)"), &[("n", &n.to_string())])),
            }
            if let Ok(mut s) = p.lock() {
                s.done = s.total;
                s.message = Some(msg);
                s.notes = notes;
            }
        };
        if self.run_inline {
            work();
        } else {
            std::thread::Builder::new().name("pdfcraft-action".into()).spawn(work).ok();
        }
        self.action_run = Some(progress);
        self.poll_action();
    }

    /// Show the running action's progress, and its summary when done.
    pub(crate) fn poll_action(&mut self) {
        let Some(p) = self.action_run.clone() else { return };
        let state = p.lock().ok().map(|mut s| s.message.take().map(|m| (m, std::mem::take(&mut s.notes))).ok_or((s.done, s.total)));
        match state {
            Some(Ok((m, notes))) => {
                self.action_run = None;
                self.wizard.notes = notes;
                self.notify(m);
            }
            Some(Err((done, total))) => {
                let m = crate::i18n::fmt(
                    tl!("Running action… file {d} of {t}"),
                    &[("d", &(done + 1).min(total.max(1)).to_string()), ("t", &total.max(1).to_string())],
                );
                if self.toast.as_ref().is_none_or(|t| t.0 != m) {
                    self.notify(m);
                }
                if let Some(ctx) = &self.ctx {
                    ctx.request_repaint_after(std::time::Duration::from_millis(200));
                }
            }
            None => self.action_run = None,
        }
    }

    /// Start: ask for the files, then run the selected action on them.
    fn start_selected_action(&mut self) {
        let Some(action) = self.wizard.selected.as_ref().and_then(|n| self.all_actions().into_iter().find(|a| &a.name == n)) else { return };
        // An action with no steps would only copy the files (Start is disabled for it too).
        if !action.steps.iter().any(Step::runs) {
            let note = dropped_note(&action).unwrap_or_else(|| tl!("This action has no steps to run.").to_string());
            return self.notify(note);
        }
        let title = crate::i18n::fmt(tl!("Files for {name}"), &[("name", &action.name)]);
        let run = move |app: &mut Self, paths: Vec<std::path::PathBuf>| {
            if !paths.is_empty() {
                // Asks for the results folder: a second picker, now that this one has closed.
                // Each file is read lazily inside the worker thread so large selections do not
                // hold every source PDF in memory at once.
                app.run_action_on_paths(action, paths);
            }
        };
        match self.action_files_override.clone() {
            Some(p) => run(self, p.into_iter().map(std::path::PathBuf::from).collect()),
            None => {
                let dialog = rfd::AsyncFileDialog::new().set_title(title).add_filter("PDF", &["pdf"]);
                self.ask(crate::pickers::Ask::Files(dialog), None, run);
            }
        }
    }
}

/// Saved actions as JSON (`[{name, description, steps: [[id, arg], …]}]`).
pub fn encode(actions: &[Action]) -> serde_json::Value {
    serde_json::Value::Array(
        actions
            .iter()
            .map(|a| {
                // Steps this build doesn't have are written back as they were read, in their places.
                let steps: Vec<serde_json::Value> = a.steps.iter().map(|s| serde_json::json!([s.id(), s.arg().unwrap_or("")])).collect();
                serde_json::json!({ "name": a.name, "description": a.description, "steps": steps })
            })
            .collect(),
    )
}

pub fn decode(v: &serde_json::Value) -> Vec<Action> {
    v.as_array()
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    let name = a["name"].as_str()?.to_string();
                    // A step mPDF no longer has (Detect form fields, say) stays in its place as a
                    // dropped step: named in the wizard, never run.
                    let steps =
                        a["steps"].as_array()?.iter().filter_map(|s| Some(Step::from_stored(s[0].as_str()?, s[1].as_str().unwrap_or("")))).collect();
                    Some(Action { name, description: a["description"].as_str().unwrap_or("").to_string(), steps, builtin: false })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What the wizard says of the steps `a` lost when it was loaded, if it lost any.
pub fn dropped_note(a: &Action) -> Option<String> {
    let names: Vec<&str> = a.skipped().into_iter().map(|name| tl!(name)).collect();
    if names.is_empty() {
        return None;
    }
    let steps = names.join(", ");
    Some(if !a.steps.iter().any(Step::runs) {
        crate::i18n::fmt(tl!("This action can't run: mPDF no longer has its steps ({steps}). Edit it to add steps."), &[("steps", &steps)])
    } else {
        crate::i18n::fmt(tl!("Steps mPDF no longer has were left out: {steps}."), &[("steps", &steps)])
    })
}

/// The Action Wizard dialog. Returns `true` to close.
pub(crate) fn body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> bool {
    if app.wizard.editing.is_some() {
        return edit_body(ui, app, t);
    }
    ui.label(egui::RichText::new(tl!("Action Wizard")).font(theme::semibold(18.0)));
    ui.add_space(8.0);
    let actions = app.all_actions();
    if app.wizard.selected.as_ref().is_none_or(|s| !actions.iter().any(|a| &a.name == s)) {
        app.wizard.selected = actions.first().map(|a| a.name.clone());
    }
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(220.0);
            egui::Frame::new().fill(t.hover).corner_radius(egui::CornerRadius::same(6)).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_width(208.0);
                ui.set_min_height(260.0);
                for a in &actions {
                    let on = app.wizard.selected.as_deref() == Some(a.name.as_str());
                    let name = if a.builtin { tl!(&a.name) } else { &a.name };
                    if ui.selectable_label(on, name).clicked() {
                        app.wizard.selected = Some(a.name.clone());
                    }
                }
            });
        });
        ui.vertical(|ui| {
            let Some(a) = actions.iter().find(|a| app.wizard.selected.as_deref() == Some(a.name.as_str())) else { return };
            let name = if a.builtin { tl!(&a.name) } else { &a.name };
            ui.label(egui::RichText::new(name).font(theme::semibold(15.0)));
            if !a.description.is_empty() {
                let description = if a.builtin { tl!(&a.description) } else { &a.description };
                ui.label(egui::RichText::new(description).color(t.text_muted));
            }
            ui.add_space(6.0);
            ui.label(egui::RichText::new(tl!("Steps")).font(theme::semibold(13.0)));
            // The steps that run, numbered; the note below names the others.
            for (i, s) in a.steps.iter().filter(|s| s.runs()).enumerate() {
                let arg = s.arg().filter(|x| !x.is_empty()).map(|x| format!(": {x}")).unwrap_or_default();
                ui.label(format!("{}. {}{arg}", i + 1, tl!(s.label())));
            }
            if let Some(note) = dropped_note(a) {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(note).color(t.text_muted));
            }
        });
    });
    // What the last run's steps said about its files, each by file and step, until the next run.
    if !app.wizard.notes.is_empty() {
        ui.add_space(8.0);
        ui.label(egui::RichText::new(tl!("Notes from the last run")).font(theme::semibold(13.0)));
        egui::ScrollArea::vertical().id_salt("action-run-notes").max_height(140.0).show(ui, |ui| {
            for note in &app.wizard.notes {
                ui.label(note);
            }
        });
    }
    ui.add_space(10.0);
    let selected_custom = app.wizard.selected.as_ref().and_then(|n| app.custom_actions.iter().position(|a| &a.name == n));
    let mut close = false;
    ui.horizontal(|ui| {
        let can_edit = !app.read_only_settings;
        let ro_tip = tl!("Custom actions can only be changed in the primary PdfCraft window.");
        if ui.add_enabled(can_edit, egui::Button::new(tl!("New Action…"))).on_disabled_hover_text(ro_tip).clicked() {
            app.wizard.editing = Some((None, Action { name: String::new(), description: String::new(), steps: Vec::new(), builtin: false }));
        }
        if let Some(i) = selected_custom {
            if ui.add_enabled(can_edit, egui::Button::new(tl!("Edit…"))).on_disabled_hover_text(ro_tip).clicked() {
                let a = app.custom_actions[i].clone();
                app.wizard.editing = Some((Some(a.name.clone()), a));
            }
            if ui.add_enabled(can_edit, egui::Button::new(tl!("Delete"))).on_disabled_hover_text(ro_tip).clicked() {
                app.custom_actions.remove(i);
                app.wizard.selected = None;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // An action with no steps would only copy the files.
            let runnable =
                actions.iter().find(|a| app.wizard.selected.as_deref() == Some(a.name.as_str())).is_some_and(|a| a.steps.iter().any(Step::runs));
            if ui.add_enabled_ui(runnable, |ui| widgets::pill_button(ui, tl_ctx!("action wizard", "Start"), true)).inner.clicked() {
                close = true;
                app.start_selected_action();
            }
            if widgets::pill_button(ui, tl!("Close"), false).clicked() {
                close = true;
            }
        });
    });
    close
}

/// Draw the custom-action editor: name, description and ordered steps; Save stays disabled until the name is
/// unique and non-empty and, for a new action, at least one step exists.
fn edit_body(ui: &mut egui::Ui, app: &mut PdfCraftApp, t: &Tokens) -> bool {
    let Some((original, a)) = app.wizard.editing.as_mut() else { return false };
    ui.label(egui::RichText::new(if original.is_some() { tl!("Edit Action") } else { tl!("New Action") }).font(theme::semibold(18.0)));
    ui.add_space(8.0);
    egui::Grid::new("action-edit").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        let name_label = ui.label(tl!("Action name:"));
        ui.add(crate::widgets::line(&mut a.name).desired_width(320.0).id_salt("action-name")).labelled_by(name_label.id);
        ui.end_row();
        let description_label = ui.label(tl!("Description:"));
        ui.add(crate::widgets::line(&mut a.description).desired_width(320.0).id_salt("action-description")).labelled_by(description_label.id);
        ui.end_row();
    });
    ui.add_space(6.0);
    ui.label(egui::RichText::new(tl!("Steps")).font(theme::semibold(13.0)));
    let mut remove = None;
    egui::Frame::new().fill(t.hover).corner_radius(egui::CornerRadius::same(6)).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if a.steps.is_empty() {
            ui.label(egui::RichText::new(tl!("Add the steps this action runs, in order.")).color(t.text_muted));
        }
        // Each step in order; one mPDF no longer has is shown in its place, kept unless removed
        // here, and never run. Only the steps that run are numbered.
        let mut number = 0;
        for (i, s) in a.steps.iter_mut().enumerate() {
            ui.push_id(i, |ui| {
                ui.horizontal(|ui| {
                    if s.runs() {
                        number += 1;
                        let step_label = ui.label(format!("{number}. {}", tl!(s.label())));
                        if let Some(arg) = s.arg_mut() {
                            ui.add(crate::widgets::line(arg).desired_width(220.0)).labelled_by(step_label.id);
                        }
                    } else {
                        let text = crate::i18n::fmt(tl!("{step} (removed from mPDF)"), &[("step", tl!(s.label()))]);
                        ui.label(egui::RichText::new(text).color(t.text_muted));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(tl!("Remove")).clicked() {
                            remove = Some(i);
                        }
                    });
                });
            });
        }
    });
    if let Some(i) = remove
        && i < a.steps.len()
    {
        a.steps.remove(i);
    }
    let all = Step::all();
    let add = &mut app.wizard.add;
    ui.horizontal(|ui| {
        craft_ui::ComboBox::from_id_salt("action-add-step").selected_text(tl!(all[(*add).min(all.len() - 1)].label())).width(240.0).show_ui(
            ui,
            |ui| {
                for (i, s) in all.iter().enumerate() {
                    ui.selectable_value(add, i, tl!(s.label()));
                }
            },
        );
        if ui.button(tl!("Add Step")).clicked() {
            a.steps.push(all[(*add).min(all.len() - 1)].clone());
        }
    });
    ui.add_space(10.0);
    let name = a.name.trim().to_string();
    let taken =
        builtin().iter().any(|b| b.name == name) || app.custom_actions.iter().any(|c| c.name == name && original.as_deref() != Some(name.as_str()));
    if taken {
        ui.label(egui::RichText::new(tl!("An action with this name already exists.")).small().color(t.text_muted));
    }
    let (mut done, mut cancel) = (false, false);
    // A saved action holding only steps mPDF no longer has saves too, even once the last of them
    // is removed, so removing one sticks; it stays unable to start until it has a step to run.
    // A new action needs a step.
    let ok = !name.is_empty() && !taken && (!a.steps.is_empty() || original.is_some());
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add_enabled_ui(ok, |ui| widgets::pill_button(ui, tl!("Save"), true)).inner.clicked() {
                done = true;
            }
            if widgets::pill_button(ui, tl!("Cancel"), false).clicked() {
                cancel = true;
            }
        });
    });
    if cancel {
        app.wizard.editing = None;
    }
    if done
        && !app.read_only_settings
        && let Some((original, mut a)) = app.wizard.editing.take()
    {
        a.name = name.clone();
        match original.and_then(|o| app.custom_actions.iter().position(|c| c.name == o)) {
            Some(i) => app.custom_actions[i] = a,
            None => app.custom_actions.push(a),
        }
        app.wizard.selected = Some(name);
    }
    false
}
