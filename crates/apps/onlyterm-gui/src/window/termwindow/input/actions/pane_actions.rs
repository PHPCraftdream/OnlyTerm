use super::*;

pub(super) fn link_copy_text(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(link) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(')')) else {
        return text;
    };
    let Some((label, target)) = link.rsplit_once("](") else {
        return text;
    };
    if label.contains("](") || label.contains(['\r', '\n']) {
        return text;
    }
    let target = if let Some(angled) = target.strip_prefix('<') {
        let Some(target) = angled.strip_suffix('>') else {
            return text;
        };
        target
    } else {
        target
    };
    if target.is_empty()
        || target
            .chars()
            .any(|c| c.is_whitespace() || c == '<' || c == '>')
    {
        return text;
    }
    target
}

impl TermWindow {
    pub(super) fn do_open_link_at_mouse_cursor(&self, _pane: &Arc<dyn Pane>) {
        // They clicked on a link, so let's open it!
        // We need to ensure that we spawn the `open` call outside of the context
        // of our window loop; on Windows it can cause a panic due to
        // triggering our WndProc recursively.
        if let Some(link) = self.current_highlight.as_ref().cloned() {
            let link = link.uri().to_string();
            onlyterm_promise::spawn::spawn(async move {
                // The address was printed by a program (or by the far end of an
                // ssh connection), not chosen by the user: see
                // `check_terminal_link` for what is opened.
                match onlyterm_open_url::open_link_from_terminal(&link) {
                    Ok(()) => log::info!("opened a link from the terminal"),
                    Err(refused) => {
                        log::warn!("not opening a link from the terminal: {refused}");
                    }
                }
            })
            .detach();
        }
    }

    pub(super) fn do_copy_link_at_mouse_cursor(&self, destination: ClipboardCopyDestination) {
        // Right-click on a hyperlink copies its URL instead of opening it;
        // see `hyperlink_click_action` for the pure decision logic.
        if let Some(link) = self.current_highlight.as_ref().cloned() {
            self.copy_to_clipboard(destination, link_copy_text(link.uri()).to_owned());
            if let Some(window) = self.window.as_ref() {
                window.invalidate();
            }
        }
    }
    // OnlyTerm: never prompt on pane/tab close, regardless of the
    // `confirm` argument any caller passes (default keybindings, mouse
    // clicks on a tab's close button, etc.) - close-confirmation overlays
    // for panes/tabs are removed entirely, not just defaulted off.
    pub(super) fn close_current_pane(&mut self, _confirm: bool) {
        let mux_window_id = self.mux_window_id;
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(mux_window_id) {
            Some(tab) => tab,
            None => return,
        };
        let pane = match tab.get_active_pane() {
            Some(p) => p,
            None => return,
        };

        mux.remove_pane(pane.pane_id());
    }

    pub(in crate::termwindow) fn close_specific_tab(&mut self, tab_idx: usize, _confirm: bool) {
        let mux = Mux::get();
        let mux_window_id = self.mux_window_id;
        let mux_window = match mux.get_window(mux_window_id) {
            Some(w) => w,
            None => return,
        };

        let tab = match mux_window.get_by_idx(tab_idx) {
            Some(tab) => Arc::clone(tab),
            None => return,
        };
        drop(mux_window);

        mux.remove_tab(tab.tab_id());
    }

    pub(super) fn close_current_tab(&mut self, _confirm: bool) {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return,
        };
        mux.remove_tab(tab.tab_id());
    }

    pub fn pane_state(&self, pane_id: PaneId) -> RefMut<'_, PaneState> {
        RefMut::map(self.pane_state.borrow_mut(), |state| {
            state.entry(pane_id).or_insert_with(PaneState::default)
        })
    }

    pub fn tab_state(&self, tab_id: TabId) -> RefMut<'_, TabState> {
        RefMut::map(self.tab_state.borrow_mut(), |state| {
            state.entry(tab_id).or_insert_with(TabState::default)
        })
    }

    /// Resize overlays to match their corresponding tab/pane dimensions
    pub fn resize_overlays(&self) {
        let mux = Mux::get();
        for state in self.tab_state.borrow().values() {
            if let Some(overlay) = state.overlay.as_ref().map(|o| &o.pane) {
                overlay.resize(self.terminal_size).ok();
            }
        }
        for (pane_id, state) in self.pane_state.borrow().iter() {
            if let Some(overlay) = state.overlay.as_ref().map(|o| &o.pane) {
                if let Some(pane) = mux.get_pane(*pane_id) {
                    let dims = pane.get_dimensions();
                    overlay
                        .resize(TerminalSize {
                            cols: dims.cols,
                            rows: dims.viewport_rows,
                            dpi: self.terminal_size.dpi,
                            pixel_height: (self.terminal_size.pixel_height
                                / self.terminal_size.rows)
                                * dims.viewport_rows,
                            pixel_width: (self.terminal_size.pixel_width / self.terminal_size.cols)
                                * dims.cols,
                        })
                        .ok();
                }
            }
        }
    }

    pub fn get_viewport(&self, pane_id: PaneId) -> Option<StableRowIndex> {
        self.pane_state(pane_id).viewport
    }

    pub fn set_viewport(
        &mut self,
        pane_id: PaneId,
        position: Option<StableRowIndex>,
        dims: RenderableDimensions,
    ) {
        let pos =
            crate::scrollbar::normalize_viewport(position, dims.scrollback_top, dims.physical_top);

        let mut state = self.pane_state(pane_id);
        if pos != state.viewport {
            state.viewport = pos;

            // This is a bit gross.  If we add other overlays that need this information,
            // this should get extracted out into a trait
            if let Some(overlay) = state.overlay.as_ref() {
                if let Some(copy) = overlay.pane.downcast_ref::<CopyOverlay>() {
                    copy.viewport_changed(pos);
                } else if let Some(qs) = overlay.pane.downcast_ref::<QuickSelectOverlay>() {
                    qs.viewport_changed(pos);
                }
            }
        }
        self.window.as_ref().unwrap().invalidate();
    }

    pub(in crate::termwindow) fn maybe_scroll_to_bottom_for_input(&mut self, pane: &Arc<dyn Pane>) {
        if self.config.scroll_to_bottom_on_input {
            self.scroll_to_bottom(pane);
        }
    }

    pub(super) fn scroll_to_top(&mut self, pane: &Arc<dyn Pane>) {
        let dims = pane.get_dimensions();
        self.set_viewport(pane.pane_id(), Some(dims.scrollback_top), dims);
    }

    pub(in crate::termwindow) fn scroll_to_bottom(&mut self, pane: &Arc<dyn Pane>) {
        self.pane_state(pane.pane_id()).viewport = None;
    }

    pub(super) fn get_active_pane_no_overlay(&self) -> Option<Arc<dyn Pane>> {
        let mux = Mux::get();
        mux.get_active_tab_for_window(self.mux_window_id)
            .and_then(|tab| tab.get_active_pane())
    }

    /// Returns a Pane that we can interact with; this will typically be
    /// the active tab for the window, but if the window has a tab-wide
    /// overlay (such as the launcher / tab navigator),
    /// then that will be returned instead.  Otherwise, if the pane has
    /// an active overlay (such as search or copy mode) then that will
    /// be returned.
    pub fn get_active_pane_or_overlay(&self) -> Option<Arc<dyn Pane>> {
        let mux = Mux::get();
        let tab = mux.get_active_tab_for_window(self.mux_window_id)?;

        let tab_id = tab.tab_id();

        if let Some(tab_overlay) = self
            .tab_state(tab_id)
            .overlay
            .as_ref()
            .map(|overlay| overlay.pane.clone())
        {
            Some(tab_overlay)
        } else {
            let pane = tab.get_active_pane()?;
            let pane_id = pane.pane_id();
            self.pane_state(pane_id)
                .overlay
                .as_ref()
                .map(|overlay| overlay.pane.clone())
                .or_else(|| Some(pane))
        }
    }

    pub(in crate::termwindow) fn get_splits(&mut self) -> Vec<PositionedSplit> {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return vec![],
        };

        let tab_id = tab.tab_id();

        if self.tab_state(tab_id).overlay.is_some() {
            vec![]
        } else {
            tab.iter_splits()
        }
    }

    pub(super) fn pos_pane_to_pane_info(pos: &PositionedPane) -> PaneInformation {
        PaneInformation {
            is_active: pos.is_active,
            is_zoomed: pos.is_zoomed,
            title: pos.pane.get_title(),
            progress: pos.pane.get_progress(),
            current_working_dir: pos
                .pane
                .get_current_working_dir(CachePolicy::AllowStale)
                .map(|url| url.to_string()),
        }
    }

    pub(super) fn get_tab_information(
        &mut self,
        active_tab_pane: Option<PaneInformation>,
    ) -> Vec<TabInformation> {
        let mux = Mux::get();
        let window = match mux.get_window(self.mux_window_id) {
            Some(window) => window,
            _ => return vec![],
        };
        let tab_index = window.get_active_idx();

        window
            .iter()
            .enumerate()
            .map(|(idx, tab)| {
                // For the active tab, use the shared active_pane computed in
                // update_title_impl (same get_pos_panes_for_tab data, same
                // is_active selection as get_panes_to_render, so identical
                // information without recomputation).
                let active_pane = if tab_index == idx {
                    active_tab_pane.clone()
                } else {
                    let panes = self.get_pos_panes_for_tab(tab);
                    panes
                        .iter()
                        .find(|p| p.is_active)
                        .map(Self::pos_pane_to_pane_info)
                };

                TabInformation {
                    tab_index: idx,
                    tab_id: tab.tab_id(),
                    is_active: tab_index == idx,
                    tab_title: tab.get_title(),
                    is_elevated: tab.is_elevated(),
                    active_pane,
                }
            })
            .collect()
    }

    pub(super) fn get_pane_information(&self) -> Vec<PaneInformation> {
        self.get_panes_to_render()
            .iter()
            .map(Self::pos_pane_to_pane_info)
            .collect()
    }

    fn get_pos_panes_for_tab(&self, tab: &Arc<Tab>) -> Vec<PositionedPane> {
        let tab_id = tab.tab_id();

        if let Some(pane) = self
            .tab_state(tab_id)
            .overlay
            .as_ref()
            .map(|overlay| overlay.pane.clone())
        {
            let size = tab.get_size();
            vec![PositionedPane {
                index: 0,
                is_active: true,
                is_zoomed: false,
                left: 0,
                top: 0,
                width: size.cols as _,
                height: size.rows as _,
                pixel_width: size.cols * self.render_metrics.cell_size.width as usize,
                pixel_height: size.rows * self.render_metrics.cell_size.height as usize,
                pane,
            }]
        } else {
            let mut panes = tab.iter_panes();
            for p in &mut panes {
                if let Some(overlay) = self.pane_state(p.pane.pane_id()).overlay.as_ref() {
                    p.pane = Arc::clone(&overlay.pane);
                }
            }
            panes
        }
    }

    pub(in crate::termwindow) fn get_panes_to_render(&self) -> Vec<PositionedPane> {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return vec![],
        };

        self.get_pos_panes_for_tab(&tab)
    }

    /// if pane_id.is_none(), removes any overlay for the specified tab.
    /// Otherwise: if the overlay is the specified pane for that tab, remove it.
    pub(in crate::termwindow) fn cancel_overlay_for_tab(
        &mut self,
        tab_id: TabId,
        pane_id: Option<PaneId>,
    ) {
        if pane_id.is_some() {
            let current = self
                .tab_state(tab_id)
                .overlay
                .as_ref()
                .map(|o| o.pane.pane_id());
            if current != pane_id {
                return;
            }
        }
        if let Some(overlay) = self.tab_state(tab_id).overlay.take() {
            Mux::get().remove_pane(overlay.pane.pane_id());
        }
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    pub fn schedule_cancel_overlay(window: Window, tab_id: TabId, pane_id: Option<PaneId>) {
        window.notify(TermWindowNotif::CancelOverlayForTab { tab_id, pane_id });
    }

    pub(in crate::termwindow) fn cancel_overlay_for_pane(&mut self, pane_id: PaneId) {
        if let Some(overlay) = self.pane_state(pane_id).overlay.take() {
            // Ungh, when I built the CopyOverlay, its pane doesn't get
            // added to the mux and instead it reports the overlaid
            // pane id.  Take care to avoid killing ourselves off
            // when closing the CopyOverlay
            if pane_id != overlay.pane.pane_id() {
                Mux::get().remove_pane(overlay.pane.pane_id());
            }
        }
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    pub fn schedule_cancel_overlay_for_pane(window: Window, pane_id: PaneId) {
        window.notify(TermWindowNotif::CancelOverlayForPane(pane_id));
    }

    pub fn assign_overlay_for_pane(&mut self, pane_id: PaneId, pane: Arc<dyn Pane>) {
        self.cancel_overlay_for_pane(pane_id);
        self.pane_state(pane_id).overlay.replace(OverlayState {
            pane,
            key_table_state: KeyTableState::default(),
        });
        self.update_title();
    }

    pub fn assign_overlay(&mut self, tab_id: TabId, overlay: Arc<dyn Pane>) {
        self.cancel_overlay_for_tab(tab_id, None);
        self.tab_state(tab_id).overlay.replace(OverlayState {
            pane: overlay,
            key_table_state: KeyTableState::default(),
        });
        self.update_title();
    }

    pub(super) fn resolve_search_pattern(
        &self,
        pattern: Pattern,
        pane: &Arc<dyn Pane>,
    ) -> MuxPattern {
        match pattern {
            Pattern::CaseSensitiveString(s) => MuxPattern::CaseSensitiveString(s),
            Pattern::CaseInSensitiveString(s) => MuxPattern::CaseInSensitiveString(s),
            Pattern::Regex(s) => MuxPattern::Regex(s),
            Pattern::CurrentSelectionOrEmptyString => {
                // The search runs over the cells, so it needs their order.
                let text = self.displayed_selection_text(pane);
                let first_line = text
                    .lines()
                    .next()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                MuxPattern::CaseSensitiveString(first_line)
            }
        }
    }
}

#[cfg(test)]
mod link_copy_tests {
    use super::link_copy_text;

    #[test]
    fn right_click_copies_markdown_destination_not_label() {
        assert_eq!(
            link_copy_text("[https://github.com/aleksey-hoffman/sigma-file-manager](<https://github.com/aleksey-hoffman/sigma-file-manager>)"),
            "https://github.com/aleksey-hoffman/sigma-file-manager"
        );
        assert_eq!(
            link_copy_text("[different label](https://example.com/Foo_(Bar)?x=1#part)"),
            "https://example.com/Foo_(Bar)?x=1#part"
        );
        assert_eq!(
            link_copy_text(" \r\n[документ](<https://example.com/%D0%B0>)\r\n "),
            "https://example.com/%D0%B0"
        );
    }

    #[test]
    fn right_click_preserves_plain_text_and_non_single_links() {
        for text in [
            "https://example.com/Foo_(Bar)",
            "plain text",
            "See [label](https://example.com)",
            "[a](https://a.example)[b](https://b.example)",
            "[label]()",
            "[label](<https://example.com)",
            "[label](https://example.com \"title\")",
            "[multi\nline](https://example.com)",
        ] {
            assert_eq!(link_copy_text(text), text);
        }
    }
}
