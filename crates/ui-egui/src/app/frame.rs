use super::*;

const IN_UI_PASS: &str = "pdfcraft-in-ui-pass";

/// Tracks whether `egui::Context::run_ui` (which runs `on_begin_pass` -> `logic` -> `ui` ->
/// `on_end_pass`) is active, vs a logic-only `egui::Context::run_logic` tick where `ui()` will
/// not run.
struct UiPassTracker;

impl egui::Plugin for UiPassTracker {
    fn debug_name(&self) -> &'static str {
        "pdfcraft_ui_pass_tracker"
    }

    fn on_begin_pass(&mut self, ui: &mut egui::Ui) {
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(IN_UI_PASS), true));
    }

    fn on_end_pass(&mut self, ui: &mut egui::Ui) {
        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(IN_UI_PASS), false));
    }
}

pub(crate) fn register_ui_pass_tracker(ctx: &egui::Context) {
    ctx.add_plugin(UiPassTracker);
}

pub(crate) fn in_ui_pass(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::unique(IN_UI_PASS)).unwrap_or(false))
}

impl PdfCraftApp {
    /// Show or update the shared progress card when `owner` already owns it, no job holds it, or
    /// a cancellable job preempts a non-cancellable print card so Cancel is never hidden.
    pub(crate) fn set_progress_notice(&mut self, owner: widgets::ProgressOwner, label: String, fraction: f32, cancellable: bool) {
        let can_take = self
            .progress_notice
            .as_ref()
            .is_none_or(|p| p.owner == owner || (p.owner == widgets::ProgressOwner::Print && owner != widgets::ProgressOwner::Print));
        if can_take {
            self.progress_notice = Some(widgets::ProgressNotice { owner, label, fraction, cancellable });
        }
    }

    /// Clear the shared progress card if `owner` currently holds it.
    pub(crate) fn clear_progress_notice(&mut self, owner: widgets::ProgressOwner) {
        if self.progress_notice.as_ref().is_some_and(|p| p.owner == owner) {
            self.progress_notice = None;
        }
    }

    /// Draw the running job's progress card, route a Cancel click only to its owner, and publish
    /// a completed fixed-PDF export once this frame's Cancel input has been processed.
    pub(super) fn show_progress(&mut self, ctx: &egui::Context) {
        let action = widgets::progress_notice(self, ctx);
        if action == widgets::ProgressAction::ClickedCancel {
            match self.progress_notice.as_ref().map(|p| p.owner) {
                Some(widgets::ProgressOwner::Optimize) => self.cancel_optimize(),
                Some(widgets::ProgressOwner::ScanClean) => self.cancel_scan_clean(),
                Some(widgets::ProgressOwner::FixedPdf) => self.cancel_fixed_pdf(),
                Some(widgets::ProgressOwner::Print) | None => {}
            }
        }
        if action != widgets::ProgressAction::HoldingCancel {
            self.poll_fixed_pdf(true);
        }
    }

    pub(super) fn sync_theme(&mut self, ctx: &egui::Context) {
        let system = ctx.system_theme().map(|theme| theme == egui::Theme::Dark);
        let kind = self.theme_preference.resolve(system, ThemeKind::Light);
        if kind != self.theme {
            self.theme = kind;
            theme::apply(ctx, kind);
        }
    }
}

/// Root-level panel salts whose 0.36 persisted state key changed in 0.37.
///
/// The shared rail and side panes now own their state. The legacy `rail` and
/// `read_right_panel` entries are inert; the former `rail-nav` footer is no longer migrated.
const PANEL_SALTS: [&str; 4] = ["tab_strip", "mode_bar", "rail", "read_right_panel"];

/// Copy persisted 0.36 panel sizes to 0.37's parent-scope key, once, before the first panel.
///
/// 0.36 stored [`egui::PanelState`] under the panel's own `Id::unique(salt)`; 0.37 derives it
/// from the parent `Ui`'s scope plus an `IdSalt`. A missing copy would reset a width the user
/// chose. The old entry is left untouched, so rolling back to 0.36 still finds it.
pub(super) fn migrate_panel_state(ui: &egui::Ui) {
    if ui.ctx().viewport_id() != egui::ViewportId::ROOT {
        return;
    }
    for salt in PANEL_SALTS {
        migrate_panel_state_from(ui, salt);
    }
}

/// Copy one 0.36 panel's state to the key derived from this exact parent `Ui`.
///
/// The parent must be the `Ui` the panel is shown in (for a nested panel, the panel's content
/// `Ui`), because 0.37's key includes that `Ui`'s scope.
pub(crate) fn migrate_panel_state_from(ui: &egui::Ui, salt: &str) {
    let old = egui::Id::unique(salt);
    let new = ui.scope_id().with_salt(egui::IdSalt::new(salt));
    if old == new || egui::PanelState::load(ui.ctx(), new).is_some() {
        return;
    }
    if let Some(state) = egui::PanelState::load(ui.ctx(), old) {
        ui.ctx().data_mut(|data| data.insert_persisted(new, state));
        log::debug!("migrated panel {salt} state {:?}", state.size());
    }
}

impl PdfCraftApp {
    /// The parts of [`eframe::App::raw_input_hook`] that must run before egui's input hooks:
    /// publish this pass's input-target generation to the control plugin, and hand the wheel
    /// input to the reduced-motion reader.
    ///
    /// A test host that drives the app without eframe's raw hook can call this first, so its
    /// frame ordering matches production instead of hiding focus-change bugs.
    #[doc(hidden)]
    pub fn prepare_raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // The control plugin's input hook runs next: give it this pass's input generation.
        if let Some(control) = &self.control {
            control.set_epoch(self.input_epoch());
        }
        // Before egui reads this frame's wheel input.
        self.scroll_speed.apply(ctx, raw);
        // The native menu's key equivalents.
        if let Some(native) = self.native_menu.as_mut() {
            native.raw_input(raw);
        }
    }
}

impl PdfCraftApp {
    /// Try to park `renderer` if it is parkable; returns `Some(delay)` if a retry is needed
    /// while a worker finishes its current render, or registers a one-shot wakeup when a
    /// watchdog-retired thread blocks parking.
    fn try_park_renderer(renderer: &pdfcraft_render::RenderPool, ctx: &egui::Context) -> Option<std::time::Duration> {
        match renderer.park_status() {
            pdfcraft_render::ParkStatus::Idle => None,
            pdfcraft_render::ParkStatus::Parkable => {
                if renderer.park() {
                    None
                } else {
                    match renderer.park_status() {
                        pdfcraft_render::ParkStatus::Parkable => Some(std::time::Duration::from_secs(1)),
                        pdfcraft_render::ParkStatus::BlockedByRetired => {
                            let wake = ctx.clone();
                            renderer.notify_when_retired_exit(move || wake.request_repaint());
                            None
                        }
                        pdfcraft_render::ParkStatus::Idle => None,
                    }
                }
            }
            pdfcraft_render::ParkStatus::BlockedByRetired => {
                // A watchdog-retired thread is preventing parking: request one wakeup when
                // it finishes instead of polling at 1 Hz while the window is otherwise idle.
                let wake = ctx.clone();
                renderer.notify_when_retired_exit(move || wake.request_repaint());
                None
            }
        }
    }

    /// Suspend rasters on views not currently shown and park their render pools once they have
    /// been hidden for [`crate::canvas::PARK_POOL_AFTER`]. Returns the soonest wakeup needed.
    fn park_hidden_tabs(&mut self, ctx: &egui::Context, shown: &[usize], now: std::time::Instant) -> Option<std::time::Duration> {
        let shown_docs: std::collections::HashSet<DocId> = shown.iter().filter_map(|&i| self.views.get(i)).map(|v| v.id).collect();
        let mut next_park: Option<std::time::Duration> = None;
        for (i, view) in self.views.iter_mut().enumerate() {
            if shown.contains(&i) {
                view.hidden_since = None;
                continue;
            }
            if shown_docs.contains(&view.id) {
                // Another tab of this document is on screen, and renders through its pool.
                view.hidden_since = None;
                view.release_rasters();
            } else if let Some(doc) = self.session.get(view.id) {
                view.suspend_rendering(&doc.renderer);
                let since = *view.hidden_since.get_or_insert(now);
                match doc.renderer.park_status() {
                    pdfcraft_render::ParkStatus::Idle => {}
                    pdfcraft_render::ParkStatus::Parkable => {
                        let elapsed = now.saturating_duration_since(since);
                        if elapsed >= crate::canvas::PARK_POOL_AFTER {
                            if let Some(retry) = Self::try_park_renderer(&doc.renderer, ctx) {
                                next_park = Some(next_park.map_or(retry, |cur| cur.min(retry)));
                            }
                        } else {
                            let remaining = crate::canvas::PARK_POOL_AFTER.saturating_sub(elapsed);
                            next_park = Some(next_park.map_or(remaining, |cur| cur.min(remaining)));
                        }
                    }
                    pdfcraft_render::ParkStatus::BlockedByRetired => {
                        let wake = ctx.clone();
                        doc.renderer.notify_when_retired_exit(move || wake.request_repaint());
                    }
                }
            }
        }
        next_park
    }

    /// Release regenerable idle resources and park every document's render pool while the window
    /// is minimized or occluded.
    ///
    /// On the CPU painter (`Renderer::Software`, plus headless tests where `renderer` is `None`),
    /// active-view `TextureHandle`s are dropped as well because the software runner drains
    /// `TextureManager`'s pending frees directly into `Composer` while hidden. On GPU backends
    /// (`Wgpu` / `OpenGl`), `eframe`'s `run_logic` does not flush `textures_delta` while hidden,
    /// so active views keep their already-uploaded GPU textures while their `RenderPool`s still
    /// clear pending work and park to free CPU worker memory.
    ///
    /// Returns `Some(delay)` if any pool was busy mid-render and should be retried after `delay`,
    /// or `None` once all pools are idle (or waiting on a watchdog-retired thread).
    pub fn release_idle_resources(&mut self, ctx: &egui::Context) -> Option<std::time::Duration> {
        self.window_idle_released = true;
        // Stop Combine preview worker threads and drop their regenerable thumbnails (the file list
        // itself lives in `combine_draft` and stays untouched).
        self.combine_thumbs.clear();
        let release_textures = !matches!(self.effects.renderer, Some(crate::effects::Renderer::Wgpu | crate::effects::Renderer::OpenGl));
        let mut next_park: Option<std::time::Duration> = None;
        let mut parked_docs = std::collections::HashSet::new();
        for view in &mut self.views {
            if let Some(doc) = self.session.get(view.id) {
                if release_textures {
                    view.suspend_rendering(&doc.renderer);
                } else {
                    view.clear_pending_renders(&doc.renderer);
                }
                if parked_docs.insert(view.id)
                    && let Some(retry) = Self::try_park_renderer(&doc.renderer, ctx)
                {
                    next_park = Some(next_park.map_or(retry, |cur| cur.min(retry)));
                }
            } else if release_textures {
                view.release_rasters();
            }
        }
        next_park
    }

    /// Keep hidden-tab parking running while the window is minimized or occluded, and release
    /// active-view rasters and render pools after [`crate::canvas::WINDOW_IDLE_RELEASE_AFTER`].
    pub(crate) fn maintain_hidden_window(&mut self, ctx: &egui::Context) {
        let window_hidden = ctx.input(|i| i.viewport().visible() == Some(false) || i.viewport().minimized == Some(true));
        if crate::effects::take_idle_release_request(ctx) {
            let still_hidden = window_hidden || ctx.input(|i| i.viewport().minimized.is_none() && i.viewport().occluded != Some(false));
            if still_hidden && !in_ui_pass(ctx) {
                let retry = self.release_idle_resources(ctx);
                crate::effects::set_idle_release_retry(ctx, retry);
            } else {
                crate::effects::set_idle_release_retry(ctx, None);
            }
            return;
        }
        // Forced UI passes on a hidden window (such as `RequestPaintWhileHidden` / `ui screenshot`)
        // are actively rendering the document and must not clear rasters beforehand.
        if in_ui_pass(ctx) || !window_hidden {
            self.window_hidden_since = None;
            self.window_idle_released = false;
            return;
        }
        let now = std::time::Instant::now();
        let since = *self.window_hidden_since.get_or_insert(now);
        let elapsed = now.saturating_duration_since(since);
        if self.window_idle_released || elapsed >= crate::canvas::WINDOW_IDLE_RELEASE_AFTER {
            if let Some(delay) = self.release_idle_resources(ctx) {
                ctx.request_repaint_after(delay);
            }
        } else {
            let shown = self.views_on_screen();
            let mut next = self.park_hidden_tabs(ctx, &shown, now);
            let remaining = crate::canvas::WINDOW_IDLE_RELEASE_AFTER.saturating_sub(elapsed);
            next = Some(next.map_or(remaining, |cur| cur.min(remaining)));
            if let Some(delay) = next {
                ctx.request_repaint_after(delay);
            }
        }
    }

    pub(crate) fn finish_render_frame(&mut self, ctx: &egui::Context) {
        self.leave_full_screen_on_unanswered_escape(ctx);
        self.finish_document_copy(ctx);
        // The Combine grid's thumbnails, whichever tab shows (renders under way still finish).
        self.combine_thumbs_frame(ctx);
        // Retire hidden documents before admitting the visible documents' textures, so the
        // three cache limits apply to the application, regardless of how many tabs are open.
        // On screen: the active tab, the comparison's old file side by side with it, and what
        // split view's other pane shows.
        let shown = self.views_on_screen();
        // The raster allowances follow the painter (the CPU painter keeps a copy of each texture).
        for view in &mut self.views {
            view.renderer = self.effects.renderer;
        }
        let now = std::time::Instant::now();
        if let Some(delay) = self.park_hidden_tabs(ctx, &shown, now) {
            ctx.request_repaint_after(delay);
        }
        // Each document on screen once: two views of it (split view) share its render pool.
        let mut done = std::collections::HashSet::new();
        for &i in &shown {
            let Some(id) = self.views.get(i).map(|v| v.id) else { continue };
            if !done.insert(id) {
                continue;
            }
            let Some(doc) = self.session.get(id) else { continue };
            let group: Vec<usize> = shown.iter().copied().filter(|&k| self.views.get(k).is_some_and(|v| v.id == id)).collect();
            match group.as_slice() {
                [only] => {
                    if let Some(view) = self.views.get_mut(*only) {
                        view.finish_render_frame(ctx, &doc.info, &doc.renderer);
                    }
                }
                _ => DocView::finish_shared_render_frame(ctx, &doc.info, &doc.renderer, &mut self.views, &group),
            }
        }
    }
}

#[cfg(test)]
mod panel_migration_tests {
    use super::*;

    fn state(width: f32) -> egui::PanelState {
        egui::PanelState { outer_rect: egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(width, 900.0)) }
    }

    /// 0.36 stored a panel's persisted size under `Id::unique(salt)`. 0.37 derives the key from
    /// the root `Ui`'s scope; the upgrade must carry the chosen width over, not reset it.
    #[test]
    fn upgrade_from_036_panel_memory_keeps_width() {
        let ctx = egui::Context::default();
        let old = egui::Id::unique("rail");
        ctx.data_mut(|d| d.insert_persisted(old, state(287.0)));
        let mut migrated = None;
        let mut new_id = None;
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            migrate_panel_state(ui);
            new_id = Some(ui.scope_id().with_salt(egui::IdSalt::new("rail")));
            migrated = egui::PanelState::load(ui.ctx(), new_id.expect("an id"));
        });
        output.drop_without_applying_deltas();
        let migrated = migrated.expect("the 0.36 panel width migrates to the 0.37 key");
        assert!((migrated.size().x - 287.0).abs() <= 1.0, "width survives: {:?}", migrated.size());
        assert_eq!(new_id.unwrap(), ctx.viewport_id().root_ui_id().with_salt(egui::IdSalt::new("rail")));
        assert!(egui::PanelState::load(&ctx, old).is_some(), "the old key stays for rollback");
    }

    /// A synthetic nested panel is keyed from its own parent `Ui`, not the root.
    /// Migrating it at the root would silently miss its 0.36 state; the fixture uses
    /// legacy rail names but does not model the current shared rail implementation.
    #[test]
    fn nested_panel_state_migrates_from_its_actual_parent_ui() {
        let ctx = egui::Context::default();
        let old = egui::Id::unique("rail-nav");
        ctx.data_mut(|d| d.insert_persisted(old, state(140.0)));
        let mut nested_id = None;
        let mut migrated = None;
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::Panel::right("rail").resizable(false).exact_size(48.0).show(ui, |ui| {
                migrate_panel_state_from(ui, "rail-nav");
                // The key egui will use for the nested panel shown in this same Ui.
                let key = ui.scope_id().with_salt(egui::IdSalt::new("rail-nav"));
                nested_id = Some(key);
                migrated = egui::PanelState::load(ui.ctx(), key);
                egui::Panel::bottom("rail-nav").resizable(false).show(ui, |_ui| {});
            });
        });
        output.drop_without_applying_deltas();
        let migrated = migrated.expect("the nested 0.36 state migrates to its parent-scoped key");
        assert_eq!(migrated.size().x, 140.0);
        assert_ne!(nested_id.unwrap(), ctx.viewport_id().root_ui_id().with_salt(egui::IdSalt::new("rail-nav")), "the nested key is not the root key");
    }

    /// The one-time copy must never overwrite state a 0.37 run has already stored.
    #[test]
    fn migration_does_not_replace_a_037_panel_state() {
        let ctx = egui::Context::default();
        let old = egui::Id::unique("rail");
        let new = ctx.viewport_id().root_ui_id().with_salt(egui::IdSalt::new("rail"));
        ctx.data_mut(|d| {
            d.insert_persisted(old, state(287.0));
            d.insert_persisted(new, state(412.0));
        });
        let output = ctx.run_ui(egui::RawInput::default(), |ui| migrate_panel_state(ui));
        output.drop_without_applying_deltas();
        let kept = egui::PanelState::load(&ctx, new).expect("the 0.37 state");
        assert_eq!(kept.size().x, 412.0);
    }

    #[test]
    fn hidden_tab_parks_render_pool_after_idle_and_wakes_on_return() {
        let mut app = PdfCraftApp::new();
        app.create_blank();
        app.create_blank();
        assert_eq!(app.views.len(), 2);
        let first_id = app.views[0].id;
        let second_id = app.views[1].id;
        // Tab 1 (second) is active, tab 0 (first) is hidden.
        assert_eq!(app.active, Some(1));
        let ctx = egui::Context::default();

        // First frame records hidden_since without parking immediately.
        app.finish_render_frame(&ctx);
        assert!(app.views[0].hidden_since.is_some());
        assert!(app.views[1].hidden_since.is_none());
        assert!(!app.session.get(first_id).unwrap().renderer.is_parked());
        assert!(!app.session.get(second_id).unwrap().renderer.is_parked());

        // Simulate PARK_POOL_AFTER elapsed while tab 0 remains hidden.
        app.views[0].hidden_since = Some(std::time::Instant::now() - crate::canvas::PARK_POOL_AFTER);
        app.finish_render_frame(&ctx);
        let first_pool = &app.session.get(first_id).unwrap().renderer;
        assert!(first_pool.is_parked(), "hidden tab's RenderPool must park after PARK_POOL_AFTER");
        assert!(!app.session.get(second_id).unwrap().renderer.is_parked(), "active tab must stay unparked");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while first_pool.threads() > 0 {
            assert!(std::time::Instant::now() < deadline, "parked tab's workers did not exit");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        // Switching back to tab 0 clears hidden_since and wakes its pool on demand.
        app.active = Some(0);
        app.views[0].need_thumbnail(0, true);
        app.finish_render_frame(&ctx);
        assert!(app.views[0].hidden_since.is_none());
        let first_pool = &app.session.get(first_id).unwrap().renderer;
        assert!(!first_pool.is_parked(), "returning to the tab must wake its RenderPool");
        assert!(first_pool.threads() > 0);
    }

    #[test]
    fn hidden_window_releases_active_rasters_and_parks_all_pools() {
        let mut app = PdfCraftApp::new();
        app.create_blank();
        let id = app.views[0].id;
        let ctx = egui::Context::default();

        // Populate a cached raster on the active view so dropping it emits a TextureManager free.
        let tex = ctx.load_texture("page-0", egui::ColorImage::filled([64, 64], egui::Color32::WHITE), egui::TextureOptions::LINEAR);
        let tex_id = tex.id();
        ctx.tex_manager().write().take_delta().clear();
        app.views[0].seed_page_texture_for_test(0, tex);
        assert_eq!(app.views[0].raster_memory().page_count, 1);

        // Minimize viewport: first pass only starts the grace-period timer.
        let mut hidden_input = egui::RawInput::default();
        hidden_input.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = Some(true);
        let _ = ctx.run_logic(&hidden_input, |c| app.maintain_hidden_window(c));
        assert!(app.window_hidden_since.is_some());
        assert!(!app.window_idle_released);
        assert_eq!(app.views[0].raster_memory().page_count, 1, "grace period keeps active rasters");

        // Brief minimize (25 s, enough for hidden tabs to park) still keeps active rasters intact.
        app.window_hidden_since = Some(std::time::Instant::now() - crate::canvas::PARK_POOL_AFTER);
        let _ = ctx.run_logic(&hidden_input, |c| app.maintain_hidden_window(c));
        assert!(!app.window_idle_released, "short minimize must not release active rasters yet");
        assert_eq!(app.views[0].raster_memory().page_count, 1, "short minimize keeps active rasters");

        // Advance past WINDOW_IDLE_RELEASE_AFTER: active rasters drop, TextureManager records the
        // free, and the active document's RenderPool parks.
        app.window_hidden_since = Some(std::time::Instant::now() - crate::canvas::WINDOW_IDLE_RELEASE_AFTER);
        let _ = ctx.run_logic(&hidden_input, |c| app.maintain_hidden_window(c));
        assert!(app.window_idle_released);
        assert_eq!(app.views[0].raster_memory().page_count, 0, "active rasters must be released");
        let mut delta = ctx.tex_manager().write().take_delta();
        assert!(delta.free.contains(&tex_id), "dropped raster texture must be queued for backend free");
        delta.clear();
        assert!(app.session.get(id).unwrap().renderer.is_parked(), "active RenderPool must park");

        // Restoring the window clears hidden state so the next visible frame renders normally.
        let mut visible_input = egui::RawInput::default();
        visible_input.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = Some(false);
        let _ = ctx.run_logic(&visible_input, |c| app.maintain_hidden_window(c));
        assert!(app.window_hidden_since.is_none());
        assert!(!app.window_idle_released);

        // Forced UI pass while hidden (`RequestPaintWhileHidden` / hidden screenshot): rasters
        // must NOT be cleared before drawing.
        register_ui_pass_tracker(&ctx);
        let tex2 = ctx.load_texture("page-0-shot", egui::ColorImage::filled([64, 64], egui::Color32::WHITE), egui::TextureOptions::LINEAR);
        app.views[0].seed_page_texture_for_test(0, tex2);
        app.window_hidden_since = Some(std::time::Instant::now() - crate::canvas::WINDOW_IDLE_RELEASE_AFTER);
        let out = ctx.run_ui(hidden_input, |ui| app.maintain_hidden_window(ui.ctx()));
        out.drop_without_applying_deltas();
        assert_eq!(app.views[0].raster_memory().page_count, 1, "forced hidden UI pass keeps active rasters");
        assert!(!app.window_idle_released);
    }
}
