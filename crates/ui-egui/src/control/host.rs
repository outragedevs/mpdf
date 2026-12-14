use super::{Host, Reply, Value, json};

impl Host for crate::PdfCraftApp {
    fn frame_cap(&self) -> Option<u32> {
        self.effects.max_fps()
    }

    /// Cancel any in-progress pointer gesture in every open view.
    fn cancel_pointer_gestures(&mut self) {
        for view in &mut self.views {
            view.cancel_pointer_gestures();
        }
    }

    /// The input target: active document, open dialog/prompt, palette and find state.
    ///
    /// Synthetic input admitted for one generation is never replayed into another document or
    /// dialog. Only these identities are hashed, never text or document content.
    fn input_epoch(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.capture_epoch().hash(&mut hasher);
        // The focused widget is part of the input target: keys typed for one field must not land
        // in another after focus moves. Only the id value is hashed, never text.
        let focused = self.ctx.as_ref().and_then(|ctx| ctx.memory(|m| m.focused())).map(|id| id.value());
        focused.hash(&mut hasher);
        hasher.finish()
    }

    /// The captured content: active document and open dialog/prompt, never keyboard focus.
    fn capture_epoch(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let doc = self.active.and_then(|i| self.views.get(i)).map(|v| v.id.0);
        doc.hash(&mut hasher);
        // Every prompt over the pages counts (a link's confirmation, a script's, the unlock and
        // full-screen prompts), not only those named here: wheel steps after one opens would go
        // to it, not the document.
        format!(
            "{:?}/{:?}/{:?}/{:?}/{:?}/{:?}",
            self.covers_pages(),
            self.dialog,
            self.password_prompt.is_some(),
            self.palette_open,
            self.close_request.is_some(),
            self.active.and_then(|i| self.views.get(i)).and_then(|v| v.find.as_ref().map(|_| true)),
        )
        .hash(&mut hasher);
        hasher.finish()
    }

    /// Control requests wait for the first UI pass that installs fonts; a font-gated early
    /// return cannot consume injected input or issue a screenshot.
    fn accepts_input(&self) -> bool {
        self.fonts_ready
    }

    fn panel(&mut self, reset: bool, params: &Value) -> Reply {
        crate::side_panels::command(self, reset, params)
    }

    fn quit(&mut self, ctx: &egui::Context) -> bool {
        self.request_quit(ctx)
    }

    fn state(&self) -> Value {
        let active = self.active.and_then(|i| self.views.get(i));
        let docs: Vec<Value> = self
            .views
            .iter()
            .enumerate()
            .filter_map(|(i, v)| {
                let d = self.session.get(v.id)?;
                Some(json!({ "tab": i, "doc": v.id.0, "name": d.name, "path": d.path, "pages": d.info.pages.len(), "dirty": d.dirty, "set_aside": v.stranded.len(), "active": self.active == Some(i) }))
            })
            .collect();
        let pending_opens: Vec<Value> = self
            .pending_opens
            .iter()
            .map(|pending| json!({ "token": pending.token, "name": pending.name, "path": pending.path }))
            .chain(self.deferred_opens.iter().map(|deferred| {
                let name = std::path::Path::new(&deferred.path).file_name().map(|n| n.to_string_lossy().into_owned());
                json!({ "token": null, "name": name, "path": deferred.path })
            }))
            .collect();
        json!({
            "side_panels": crate::side_panels::state(self),
            "documents": docs,
            "pending_opens": pending_opens,
            "active": active.map(|v| json!({
                "doc": v.id.0,
                "page": v.current + 1,
                "zoom_percent": (v.zoom * 100.0).round(),
                "fit": format!("{:?}", v.fit),
                "layout": format!("{:?}", v.layout),
                "continuous": v.continuous(),
                "page_gaps": v.show_page_gaps,
                "organize": v.organize,
                "grid_zoom": v.grid_zoom(),
                "thumbnail_zoom": v.thumbnail_zoom(),
                // Pages picked in the organize grid or the Pages panel (empty: the current page).
                "selected_pages": v.selected.iter().map(|p| p + 1).collect::<Vec<_>>(),
                "auto_scrolling": v.auto_scrolling(),
                "raster_memory": v.raster_memory(),
                "viewport": [v.viewport_rect().min.x, v.viewport_rect().min.y, v.viewport_rect().max.x, v.viewport_rect().max.y],
                "find_open": v.find.is_some(),
                "page_errors": v.page_errors().iter().map(|(p, e)| json!({ "page": p + 1, "error": e })).collect::<Vec<_>>(),
                // Pages cut at the renderer's limits (#623), 1-based.
                "cut_pages": v.cut_pages().iter().map(|p| p + 1).collect::<Vec<_>>(),
                // Where pages are on screen (points), to aim ui.click / ui.drag at page content.
                "pages_on_screen": v.visible_page_rects().iter().map(|(p, r)| json!({ "page": p + 1, "rect": [r.min.x, r.min.y, r.max.x, r.max.y] })).collect::<Vec<_>>(),
                "selected_comment": v.comments.selected.map(|(p, i)| json!({ "page": p + 1, "index": i + 1 })),
                // Every selected comment (⌘-click adds), the one with the handles first.
                "selected_comments": v.comments.selection().iter().map(|(p, i)| json!({ "page": p + 1, "index": i + 1 })).collect::<Vec<_>>(),
                "comment_composer_open": v.comments.composer.is_some(),
            })),
            // The Combine files tab: how its files show, and each grid thumbnail's state.
            "combine": {
                "showing": self.combine_showing(),
                "view": self.combine_view.as_str(),
                "zoom": self.combine_zoom,
                "files": self.combine_draft.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
                "selected": self.combine_selection(),
                "thumbnails": self.combine_thumbnails().iter().map(|t| format!("{t:?}")).collect::<Vec<_>>(),
                "expanded": self.combine_expanded().iter().filter_map(|i| self.combine_draft.get(*i).map(|f| f.name.clone())).collect::<Vec<_>>(),
                "preview": self.combine_preview().map(|(file, page, render)| json!({ "file": file, "page": page + 1, "render": format!("{render:?}") })),
            },
            "quick_tool": match self.quick_tool {
                crate::QuickTool::Select => "select".to_string(),
                crate::QuickTool::Hand => "hand".to_string(),
                crate::QuickTool::Crop => "crop".to_string(),
                crate::QuickTool::EnhanceCamera => "enhance-camera".to_string(),
                crate::QuickTool::Redact => "redact".to_string(),
                crate::QuickTool::AddText => "add-text".to_string(),
                crate::QuickTool::EditText => "edit-text".to_string(),
                crate::QuickTool::Link => "link".to_string(),
                crate::QuickTool::SignArea { certify: false } => "sign".to_string(),
                crate::QuickTool::SignArea { certify: true } => "certify".to_string(),
                crate::QuickTool::MarqueeZoom => "marquee-zoom".to_string(),
                crate::QuickTool::Snapshot => "snapshot".to_string(),
                crate::QuickTool::ColumnSelect => "column-select".to_string(),
                crate::QuickTool::Stamp(k) => format!("stamp-{}", k.name().trim_start_matches("PC").to_ascii_lowercase()),
                crate::QuickTool::CustomStamp(i) => format!("custom-stamp-{i}"),
                crate::QuickTool::Fill(f) => format!("fill-{}", f.command().trim_start_matches("sign.fill.")),
                crate::QuickTool::Field(f) => format!("field-{}", f.command().trim_start_matches("form.add.")),
                crate::QuickTool::Comment(t) => t.command().trim_start_matches("comment.").to_string(),
            },
            "home": self.active.is_none(),
            "mode": format!("{:?}", self.mode),
            "default_mode": self.default_mode,
            "hotbar": self.hotbar,
            "layout": self.ui_layout,
            "menu_bar_hidden": self.classic_menu_hidden,
            "comment_tool_pinned": self.comment_prefs.pinned,
            // Home's pinned folders, in order, and whether each is folded down to its heading.
            "pinned_folders": self.pinned.folders.iter().map(|f| json!({ "folder": f, "collapsed": self.pinned.collapsed.contains(f) })).collect::<Vec<_>>(),
            "left_panel": if self.left_open { json!(format!("{:?}", self.left)) } else { Value::Null },
            // Where the panes are: Klassisch's places are fixed (tools right, navigation left);
            // Modern's choice stays stored for Modern.
            "tools_side": if self.classic() || self.side_panels.tools_on_right() { "right" } else { "left" },
            "rail_side": if !self.classic() && self.side_panels.rail_on_right() { "right" } else { "left" },
            "right_panel": self.right.map(|r| format!("{r:?}")),
            "hidden_interface": self.hidden_interface().to_json(),
            "dialog": self.dialog.map(|d| format!("{d:?}")),
            "palette_open": self.palette_open,
            "theme": format!("{:?}", self.theme),
            "theme_preference": self.theme_preference,
            "show_page_edge_shadows": self.show_page_edge_shadows,
            "reduced_effects": {
                "mode": self.effects.mode.name(),
                "active": self.effects.reduced(),
                "software_renderer": self.effects.software_renderer(),
                "max_fps": self.effects.max_fps(),
            },
            "language": self.language,
            "notice": self.toast.as_ref().map(|t| t.0.clone()),
            "progress": self.progress_notice.as_ref().map(|p| json!({ "label": p.label, "fraction": p.fraction })),
            "password_prompt": self.password_prompt.is_some(),
            "close_prompt": self.close_request.is_some(),
            // The dialog or prompt holding the window's input, by its title, or null.
            "modal": self.modal_title(),
            // What draws the window (`wgpu`, `gl` or `software`), or null before the app says.
            "renderer": self.effects.renderer.map(crate::effects::Renderer::name),
        })
    }

    fn command(&mut self, id: &str) -> Reply {
        let spec = pdfcraft_engine::commands::command(id).ok_or_else(|| format!("unknown command {id:?} (see ui.commands)"))?;
        if !self.command_enabled(spec) {
            return Err(format!("{id} is disabled right now"));
        }
        if id == "file.new_window" {
            self.launch_new_window(&crate::new_window::NewWindowRequest::default())?;
            return Ok(json!({ "ran": id }));
        }
        if id == "file.open_in_new_window" {
            let index = self.active.ok_or_else(|| "Open a document first".to_string())?;
            self.open_tab_in_new_window_result(index, None)?;
            return Ok(json!({ "ran": id }));
        }
        if self.read_only_settings {
            match id {
                "file.clear_recent" => return Err("Recent files can only be cleared in the primary window.".into()),
                "file.pin_folder" => return Err("Pinned folders can only be changed in the primary window.".into()),
                "sign.fill.signature.remove" | "sign.fill.initials.remove" => {
                    return Err("Saved signatures can only be changed in the primary window.".into());
                }
                _ => {}
            }
        }
        self.execute(id);
        Ok(json!({ "ran": id }))
    }

    fn commands(&self) -> Value {
        let mut list: Vec<Value> = pdfcraft_engine::commands::COMMANDS
            .iter()
            .map(|c| json!({ "id": c.id, "label": c.label, "menu": c.menu, "enabled": self.command_enabled(c), "shortcut": c.shortcut_for(cfg!(target_os = "macos")).map(|s| s.label(cfg!(target_os = "macos"))) }))
            .collect();
        list.push(json!({"id": "ui.panel", "label": "Side panel", "enabled": true, "params": "panel: tools or side; open: boolean; width: number (clamped to the panel's limits)"}));
        json!({ "commands": list })
    }

    fn set(&mut self, key: &str, value: &str) -> Reply {
        self.set_option(key, value).map(|()| json!({ "set": key, "value": value }))
    }

    fn open(&mut self, path: &str) -> Reply {
        match self.open_path(path) {
            crate::OpenOutcome::Opened => Ok(json!({ "opened": path, "password_prompt": self.password_prompt.is_some() })),
            crate::OpenOutcome::Focused => Ok(json!({ "opened": path, "focused": true })),
            crate::OpenOutcome::Pending => Ok(json!({ "accepted": path, "pending": true })),
            crate::OpenOutcome::Failed => Err(self.toast.as_ref().map(|t| t.0.clone()).unwrap_or_else(|| format!("couldn't open {path}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::control::Host as _;

    /// A link's confirmation opening between two `ui.wheel` steps changes the input target, so
    /// the rest of the turn is cancelled and does not go to the prompt.
    #[test]
    fn a_link_prompt_changes_the_input_target() {
        let mut app = crate::PdfCraftApp::new();
        let before = app.capture_epoch();
        app.pending_link = Some(crate::state::PendingLink { url: "https://example.invalid/".into(), origin: crate::state::LinkOrigin::Link });
        assert_ne!(app.capture_epoch(), before);
        app.pending_link = None;
        assert_eq!(app.capture_epoch(), before);
    }

    #[test]
    fn ui_command_exposes_and_runs_file_new_window() {
        let launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&launched);
        let mut app = crate::PdfCraftApp::new();
        app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            sink.lock().unwrap().push(req.clone());
            Ok(())
        }));
        let commands = app.commands();
        let listed =
            commands["commands"].as_array().unwrap().iter().find(|c| c["id"] == "file.new_window").expect("ui.commands lists file.new_window");
        assert_eq!(listed["enabled"], true);
        let reply = app.command("file.new_window").expect("ui.command runs file.new_window");
        assert_eq!(reply["ran"], "file.new_window");
        assert_eq!(
            launched.lock().unwrap().as_slice(),
            &[crate::new_window::NewWindowRequest { javascript: Some(app.session.javascript()), ..Default::default() }]
        );

        // Failure propagates to the automation caller instead of claiming success.
        app.new_window_launcher = Some(std::sync::Arc::new(|_| Err("spawn denied".into())));
        let err = app.command("file.new_window").expect_err("failed launch must return an error");
        assert!(err.contains("spawn denied"), "{err}");

        app.new_window_launcher = None;
        let unavailable = app.command("file.new_window").expect_err("missing launcher must return an error");
        assert!(unavailable.contains("not available"), "{unavailable}");

        // Commands blocked in read-only secondary windows return an actionable error over `ui.command`.
        app.read_only_settings = true;
        app.recent.push(crate::RecentFile { name: "r.pdf".into(), path: "/tmp/r.pdf".into(), pages: 1, size: 10 });
        assert!(app.command("file.clear_recent").is_err(), "blocked clear_recent returns an error");
        assert!(app.command("file.pin_folder").is_err(), "blocked pin_folder returns an error");
        app.read_only_settings = false;

        // `file.open_in_new_window` moves the active tab through the control channel with
        // child-open confirmation and surfaces errors for unsaved documents.
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("pdfcraft-ui-cmd-move-{}-{nonce}", std::process::id()));
        let store = crate::RecoveryStore::new(&dir);
        let pdf = pdfcraft_engine::Session::new().create_blank(595.0, 842.0, 2).unwrap();
        let fp = crate::RecoveryStore::content_fingerprint(&pdf);
        app.enable_recovery(store.clone());
        let launched2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink2 = std::sync::Arc::clone(&launched2);
        app.new_window_launcher = Some(std::sync::Arc::new(move |req| {
            sink2.lock().unwrap().push(req.clone());
            Ok(())
        }));
        app.open_bytes("a.pdf", Some("/tmp/a.pdf".into()), pdf.to_vec()).unwrap();
        app.open_bytes("b.pdf", Some("/tmp/b.pdf".into()), pdf.to_vec()).unwrap();
        assert_eq!(app.active, Some(1));
        let moved = app.command("file.open_in_new_window").expect("moves active saved tab");
        assert_eq!(moved["ran"], "file.open_in_new_window");
        let req = launched2.lock().unwrap().remove(0);
        assert_eq!(req.path.as_deref(), Some("/tmp/b.pdf"));
        let ack = req.open_ack.expect("creates open-ack");
        store.write_open_ack_with_fingerprint(&ack, true, Some(&fp));
        app.poll_pending_window_moves(&egui::Context::default());
        assert_eq!(app.views.len(), 1);
        assert_eq!(app.session.get(app.views[0].id).unwrap().name, "a.pdf");

        // Non-encrypted pathless tab hands off cleanly through ui.command when recovery is enabled.
        app.open_bytes("unsaved.pdf", None, pdf.to_vec()).unwrap();
        let handoff = app.command("file.open_in_new_window").expect("pathless non-encrypted tab hands off");
        assert_eq!(handoff["ran"], "file.open_in_new_window");
        let handoff_req = launched2.lock().unwrap().remove(0);
        assert!(handoff_req.path.is_none());
        let handoff_name = handoff_req.handoff.expect("stages --handoff bundle");
        let handoff_ack = handoff_req.open_ack.expect("creates open-ack for handoff");
        let (_, handoff_bytes) = store.take_handoff(&handoff_name).expect("consumes handoff bundle");
        let handoff_fp = crate::RecoveryStore::content_fingerprint(&handoff_bytes);
        store.write_open_ack_with_fingerprint(&handoff_ack, true, Some(&handoff_fp));
        app.poll_pending_window_moves(&egui::Context::default());
        assert_eq!(app.views.len(), 1);

        // Encrypted unsaved tab still returns an actionable error through ui.command.
        app.open_bytes("secret.pdf", None, pdf.to_vec()).unwrap();
        let secret_id = app.views[1].id;
        app.session
            .apply(secret_id, pdfcraft_engine::Edit::Protect(pdfcraft_engine::Protection { open_password: Some("pw".into()), ..Default::default() }))
            .unwrap();
        let err = app.command("file.open_in_new_window").expect_err("encrypted unsaved tab must return an error");
        assert!(err.contains("Save the encrypted document first"), "{err}");
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every dialog or prompt that holds the window is named in `ui.state`, so a measuring agent
    /// whose wheel steps went to one can tell; the full-screen question too, which does not
    /// count as modal. A script's question needs a running script and is left to the shared list
    /// in `open_modal`.
    #[test]
    fn every_modal_prompt_has_a_title() {
        use pdfcraft_engine::DocId;
        type Set = fn(&mut crate::PdfCraftApp);
        let prompts: [(Set, &str, bool); 9] = [
            (|a| a.dialog = Some(crate::Dialog::About), "About", true),
            (|a| a.close_request = Some(crate::CloseRequest::All), "Save changes?", true),
            (
                |a| {
                    a.password_prompt = Some(crate::PasswordPrompt {
                        name: "a.pdf".into(),
                        path: None,
                        bytes: Default::default(),
                        stamp: None,
                        input: String::new(),
                        error: None,
                        activate: true,
                        recovered: None,
                        then: None,
                        after_open: None,
                        display_override: None,
                        launch_options: Vec::new(),
                        open_ack: None,
                    })
                },
                "Password required",
                true,
            ),
            (
                |a| {
                    a.unlock_prompt = Some(crate::UnlockPrompt { doc: DocId(1), name: "a.pdf".into(), input: String::new(), error: None, then: None })
                },
                "Unlock",
                true,
            ),
            (
                |a| a.pending_link = Some(crate::PendingLink { url: "https://example.invalid/".into(), origin: crate::LinkOrigin::Link }),
                "Open this web page?",
                true,
            ),
            (
                |a| a.pending_link = Some(crate::PendingLink { url: "MAILTO:a@example.invalid".into(), origin: crate::LinkOrigin::Script }),
                "Write this email?",
                true,
            ),
            (
                |a| {
                    a.pending_remote_link = Some(crate::PendingRemoteLink {
                        source: DocId(1),
                        path: "b.pdf".into(),
                        destination: pdfcraft_render::RemoteDestination::Default,
                    })
                },
                "Open this local PDF?",
                true,
            ),
            (|a| a.pending_full_screen = Some(DocId(1)), "Open in Full Screen mode?", false),
            (|_| {}, "", false),
        ];
        for (set, title, modal) in prompts {
            let mut app = crate::PdfCraftApp::new();
            set(&mut app);
            assert_eq!(app.modal_title().as_deref(), (!title.is_empty()).then_some(title), "{title}");
            assert_eq!(app.modal_open(), modal, "{title}");
        }
    }
}
