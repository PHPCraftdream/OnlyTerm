use super::policy::HostedPaneLayout;
use super::*;
use onlyterm_codec::*;

fn hosted_split() -> SplitPane {
    SplitPane {
        pane_id: 42,
        split_request: onlyterm_mux::tab::SplitRequest::default(),
        command: None,
        command_dir: None,
        domain: onlyterm_config::keyassignment::SpawnTabDomain::CurrentPaneDomain,
        move_pane_id: None,
    }
}

#[test]
fn test_pdu_policy_unrestricted_allows_all() {
    let policy = PduPolicy::Unrestricted;

    // Test a few representative PDU types - all should be allowed
    assert!(policy.is_allowed(&onlyterm_codec::Pdu::Ping(Ping {})));

    // The most dangerous PDU should be allowed in unrestricted mode
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::SpawnV2(onlyterm_codec::SpawnV2 {
            domain: onlyterm_config::keyassignment::SpawnTabDomain::CurrentPaneDomain,
            window_id: None,
            command: None,
            command_dir: None,
            size: Default::default(),
            workspace: "".to_string(),
            attach: false,
        }))
    );

    // Test a layout manipulation PDU should also be allowed
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::SplitPane(onlyterm_codec::SplitPane {
            pane_id: 0,
            split_request: Default::default(),
            command: None,
            command_dir: None,
            domain: onlyterm_config::keyassignment::SpawnTabDomain::CurrentPaneDomain,
            move_pane_id: None,
        }))
    );
}

#[test]
fn test_pdu_policy_elevated_allowlist_allows_only_allowed_pdus() {
    let policy = PduPolicy::ElevatedSinglePaneAllowList;

    // Allowed PDUs - these should all return true

    // GetCodecVersion/SetClientId: unconditional parts of every client
    // attach handshake (see Client::verify_version_compat) -- rejecting
    // either of these breaks attaching to the elevated channel at all.
    assert!(policy.is_allowed(&onlyterm_codec::Pdu::GetCodecVersion(GetCodecVersion {})));
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::SetClientId(SetClientId {
            client_id: onlyterm_mux::client::ClientId::default(),
            is_proxy: false,
        }))
    );
    assert!(policy.is_allowed(&onlyterm_codec::Pdu::Ping(Ping {})));
    assert!(policy.is_allowed(&onlyterm_codec::Pdu::ListPanes(ListPanes {})));
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::GetPaneRenderChanges(
            GetPaneRenderChanges { pane_id: 0 }
        ))
    );
    assert!(policy.is_allowed(&onlyterm_codec::Pdu::GetLines(GetLines {
        pane_id: 0,
        lines: vec![],
    })));
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::WriteToPane(WriteToPane {
            pane_id: 0,
            data: vec![],
        }))
    );
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::SendPaste(SendPaste {
            pane_id: 0,
            data: "".to_string(),
        }))
    );
    assert!(policy.is_allowed(&onlyterm_codec::Pdu::Resize(Resize {
        pane_id: 0,
        containing_tab_id: 0,
        size: Default::default(),
    })));
    assert!(policy.is_allowed(&onlyterm_codec::Pdu::KillPane(KillPane { pane_id: 0 })));

    // SendKeyDown/SendMouseEvent: the actual client->server input path
    // ClientPane uses for ordinary keyboard/mouse input, not a
    // server->client notification -- an earlier version of this allow-list
    // rejected these on that mistaken assumption, which broke ALL keyboard
    // typing (though not paste, which uses a different PDU) in an elevated
    // tab. See is_allowed's doc comment for the live-confirmed symptom.
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::SendKeyDown(SendKeyDown {
            pane_id: 0,
            event: termwiz::input::KeyEvent {
                key: termwiz::input::KeyCode::Char('a'),
                modifiers: termwiz::input::Modifiers::NONE,
            },
            input_serial: onlyterm_codec::InputSerial::next(),
        }))
    );
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::SendMouseEvent(SendMouseEvent {
            pane_id: 0,
            event: onlyterm_term::input::MouseEvent {
                kind: onlyterm_term::input::MouseEventKind::Press,
                x: 0,
                y: 0,
                x_pixel_offset: 0,
                y_pixel_offset: 0,
                button: onlyterm_term::input::MouseButton::Left,
                modifiers: onlyterm_term::input::KeyModifiers::NONE,
            },
        }))
    );
}

#[test]
fn elevated_policy_accepts_only_constrained_split_shape() {
    let policy = PduPolicy::ElevatedSinglePaneAllowList;
    let request = hosted_split();
    assert!(
        policy.is_allowed(&Pdu::SplitPane(request)),
        "a user-requested split with no client-supplied command must be allowed"
    );

    let mut request = hosted_split();
    request.split_request.size = onlyterm_mux::tab::SplitSize::Cells(10);
    assert!(policy.is_allowed(&Pdu::SplitPane(request)));
}

#[test]
fn elevated_policy_rejects_split_that_can_escape_the_hosted_tab() {
    let policy = PduPolicy::ElevatedSinglePaneAllowList;

    let mut request = hosted_split();
    request.command = Some(portable_pty::CommandBuilder::new_default_prog());
    assert!(!policy.is_allowed(&Pdu::SplitPane(request)));

    let mut request = hosted_split();
    request.command_dir = Some("other-directory".to_string());
    assert!(!policy.is_allowed(&Pdu::SplitPane(request)));

    let mut request = hosted_split();
    request.move_pane_id = Some(99);
    assert!(!policy.is_allowed(&Pdu::SplitPane(request)));

    let mut request = hosted_split();
    request.domain = onlyterm_config::keyassignment::SpawnTabDomain::DefaultDomain;
    assert!(!policy.is_allowed(&Pdu::SplitPane(request)));

    let mut request = hosted_split();
    request.split_request.top_level = true;
    assert!(!policy.is_allowed(&Pdu::SplitPane(request)));

    let mut request = hosted_split();
    request.split_request.target_is_second = false;
    assert!(!policy.is_allowed(&Pdu::SplitPane(request)));

    for size in [
        onlyterm_mux::tab::SplitSize::Cells(0),
        onlyterm_mux::tab::SplitSize::Cells(usize::MAX),
        onlyterm_mux::tab::SplitSize::Percent(0),
        onlyterm_mux::tab::SplitSize::Percent(100),
    ] {
        let mut request = hosted_split();
        request.split_request.size = size;
        assert!(!policy.is_allowed(&Pdu::SplitPane(request)));
    }
}

#[test]
fn elevated_split_geometry_rejects_zero_width_and_overflow() {
    use onlyterm_mux::tab::SplitSize;

    for total in 0..3 {
        assert!(!PduPolicy::hosted_split_size_fits(
            total,
            SplitSize::Cells(1)
        ));
    }
    for (total, size) in [
        (3, SplitSize::Cells(2)),
        (5, SplitSize::Cells(4)),
        (5, SplitSize::Cells(usize::MAX)),
        (3, SplitSize::Percent(99)),
    ] {
        assert!(!PduPolicy::hosted_split_size_fits(total, size));
    }
    for (total, size) in [
        (3, SplitSize::Cells(1)),
        (5, SplitSize::Cells(3)),
        (5, SplitSize::Percent(50)),
    ] {
        assert!(PduPolicy::hosted_split_size_fits(total, size));
    }
}

#[test]
fn elevated_split_stays_inside_one_hosted_tab_and_respects_pane_limit() {
    let pane = |pane_id, tab_id, width, height| HostedPaneLayout {
        pane_id,
        tab_id,
        width,
        height,
    };
    let request = hosted_split();
    let one = [pane(42, 7, 80, 24)];
    assert!(PduPolicy::hosted_split_target_allowed(&request, &one, 0));
    assert!(!PduPolicy::hosted_split_target_allowed(&request, &one, 1));
    assert!(PduPolicy::hosted_split_target_allowed(
        &request,
        &[one[0], pane(43, 7, 40, 24)],
        0
    ));

    let mut unknown_target = hosted_split();
    unknown_target.pane_id = 99;
    assert!(!PduPolicy::hosted_split_target_allowed(
        &unknown_target,
        &one,
        0
    ));
    assert!(!PduPolicy::hosted_split_target_allowed(
        &request,
        &[one[0], pane(43, 8, 80, 24)],
        0
    ));
    assert!(!PduPolicy::hosted_split_target_allowed(
        &request,
        &[pane(42, 7, 2, 24)],
        0
    ));
    let mut vertical = hosted_split();
    vertical.split_request.direction = onlyterm_mux::tab::SplitDirection::Vertical;
    assert!(!PduPolicy::hosted_split_target_allowed(
        &vertical,
        &[pane(42, 7, 80, 2)],
        0
    ));
    assert!(!PduPolicy::hosted_split_target_allowed(&request, &[], 0));
    assert!(!PduPolicy::hosted_split_target_allowed(&request, &one, 15));
    let full: Vec<_> = (42..58).map(|id| pane(id, 7, 80, 24)).collect();
    assert!(!PduPolicy::hosted_split_target_allowed(&request, &full, 0));
}

#[test]
fn elevated_split_authorization_rejects_an_unhosted_pane_before_scheduling() {
    let mux = onlyterm_mux::Mux::new(None);
    let split = Pdu::SplitPane(hosted_split());
    assert!(PduPolicy::ElevatedSinglePaneAllowList.is_allowed(&split));
    assert!(!PduPolicy::ElevatedSinglePaneAllowList.authorize(&split, &mux, 0));
    assert!(PduPolicy::Unrestricted.authorize(&split, &mux, 0));
}

#[test]
fn test_pdu_policy_elevated_allowlist_rejects_dangerous_pdus() {
    let policy = PduPolicy::ElevatedSinglePaneAllowList;

    // Rejected PDUs - these should all return false
    // The most dangerous: arbitrary process spawn
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::SpawnV2(onlyterm_codec::SpawnV2 {
            domain: onlyterm_config::keyassignment::SpawnTabDomain::CurrentPaneDomain,
            window_id: None,
            command: None,
            command_dir: None,
            size: Default::default(),
            workspace: "".to_string(),
            attach: false,
        }))
    );

    // Top-level layout mutation is still outside the hosted-pane split contract.
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::SplitPane(onlyterm_codec::SplitPane {
            pane_id: 0,
            split_request: onlyterm_mux::tab::SplitRequest {
                top_level: true,
                ..Default::default()
            },
            command: None,
            command_dir: None,
            domain: onlyterm_config::keyassignment::SpawnTabDomain::CurrentPaneDomain,
            move_pane_id: None,
        }))
    );
    assert!(!policy.is_allowed(&onlyterm_codec::Pdu::MovePaneToNewTab(
        onlyterm_codec::MovePaneToNewTab {
            pane_id: 0,
            window_id: None,
            workspace_for_new_window: None,
        }
    )));
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::SetPaneZoomed(SetPaneZoomed {
            pane_id: 0,
            containing_tab_id: 0,
            zoomed: false,
        }))
    );
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::RotatePanes(RotatePanes {
            pane_id: 0,
            direction: onlyterm_config::keyassignment::RotationDirection::Clockwise,
        }))
    );
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::SwapActivePaneWithIndex(
            SwapActivePaneWithIndex {
                active_pane_id: 0,
                with_pane_index: 0,
                keep_focus: false,
            }
        ))
    );
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::ActivatePaneDirection(
            ActivatePaneDirection {
                pane_id: 0,
                direction: onlyterm_config::keyassignment::PaneDirection::Up,
            }
        ))
    );
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::AdjustPaneSize(AdjustPaneSize {
            pane_id: 0,
            direction: onlyterm_config::keyassignment::PaneDirection::Up,
            amount: 0,
        }))
    );

    // Workspace and window management
    assert!(!policy.is_allowed(&onlyterm_codec::Pdu::SetWindowWorkspace(
        SetWindowWorkspace {
            window_id: 0,
            workspace: "".to_string(),
        }
    )));
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::RenameWorkspace(RenameWorkspace {
            old_workspace: "".to_string(),
            new_workspace: "".to_string(),
        }))
    );

    // Client identity management: GetClientList enumerates ALL connected
    // clients (information disclosure beyond this session's own scope) and
    // is still rejected. SetClientId only writes this session's own
    // identity and is unconditionally sent by verify_version_compat as
    // part of every attach handshake -- it is now allow-listed (see
    // test_pdu_policy_elevated_allowlist_allows_only_allowed_pdus).
    assert!(!policy.is_allowed(&onlyterm_codec::Pdu::GetClientList(GetClientList)));

    // Scrollback manipulation
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::EraseScrollbackRequest(
            EraseScrollbackRequest {
                pane_id: 0,
                erase_mode: onlyterm_config::keyassignment::ScrollbackEraseMode::ScrollbackOnly,
            }
        ))
    );
    assert!(
        !policy.is_allowed(&onlyterm_codec::Pdu::SearchScrollbackRequest(
            SearchScrollbackRequest {
                pane_id: 0,
                pattern: onlyterm_mux::pane::Pattern::CaseSensitiveString("".to_string()),
                range: 0..0,
                limit: None,
            }
        ))
    );

    // Credential query. GetCodecVersion is NOT rejected -- see
    // test_pdu_policy_elevated_allowlist_allows_only_allowed_pdus.
    assert!(!policy.is_allowed(&onlyterm_codec::Pdu::GetTlsCreds(GetTlsCreds {})));

    // NOTE: SetPalette, SetFocusedPane, WindowTitleChanged and
    // TabTitleChanged are deliberately NOT rejected -- see
    // test_pdu_policy_elevated_allowlist_allows_presentation_state.
}

/// The presentation/bookkeeping PDUs the GUI pushes for a session it already
/// owns. These carry no privileged effect -- they cannot spawn a process,
/// read pane content, or enumerate anything outside this session -- and
/// rejecting them actively breaks the tab: `SetPalette` in particular left a
/// live elevated pane rendering with the default colour scheme while the GUI
/// drew it with the user's, which showed up as pasted text on a grey
/// background that was only readable once selected.
#[test]
fn test_pdu_policy_elevated_allowlist_allows_presentation_state() {
    let policy = PduPolicy::ElevatedSinglePaneAllowList;

    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::SetPalette(SetPalette {
            pane_id: 0,
            palette: Default::default(),
        }))
    );
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::SetFocusedPane(SetFocusedPane {
            pane_id: 0
        }))
    );
    assert!(policy.is_allowed(&onlyterm_codec::Pdu::WindowTitleChanged(
        WindowTitleChanged {
            window_id: 0,
            title: "".to_string(),
        }
    )));
    assert!(
        policy.is_allowed(&onlyterm_codec::Pdu::TabTitleChanged(TabTitleChanged {
            tab_id: 0,
            title: "".to_string(),
        }))
    );
}

/// A `Pane` whose only interesting property is the keyboard encoding it
/// reports; everything else is held constant so that `compute_changes` sees
/// no other reason to consider the pane changed.
struct FixedPane {
    keyboard_encoding: parking_lot::Mutex<termwiz::input::KeyboardEncoding>,
    writer: parking_lot::Mutex<Vec<u8>>,
}

impl FixedPane {
    fn new() -> Self {
        Self {
            keyboard_encoding: parking_lot::Mutex::new(termwiz::input::KeyboardEncoding::Xterm),
            writer: parking_lot::Mutex::new(vec![]),
        }
    }
}

impl onlyterm_mux::pane::Pane for FixedPane {
    fn pane_id(&self) -> onlyterm_mux::pane::PaneId {
        1
    }

    fn get_keyboard_encoding(&self) -> termwiz::input::KeyboardEncoding {
        *self.keyboard_encoding.lock()
    }

    fn get_cursor_position(&self) -> onlyterm_mux::renderable::StableCursorPosition {
        onlyterm_mux::renderable::StableCursorPosition::default()
    }

    fn get_current_seqno(&self) -> termwiz::surface::SequenceNo {
        1
    }

    fn get_changed_since(
        &self,
        _lines: std::ops::Range<StableRowIndex>,
        _seqno: termwiz::surface::SequenceNo,
    ) -> onlyterm_rangeset::RangeSet<StableRowIndex> {
        onlyterm_rangeset::RangeSet::new()
    }

    fn get_lines(
        &self,
        lines: std::ops::Range<StableRowIndex>,
    ) -> (StableRowIndex, Vec<termwiz::surface::Line>) {
        let attrs = termwiz::cell::CellAttributes::default();
        let count = (lines.end - lines.start).max(1) as usize;
        (
            lines.start,
            (0..count)
                .map(|_| termwiz::surface::Line::from_text("", &attrs, 1, None))
                .collect(),
        )
    }

    fn with_lines_mut(
        &self,
        lines: std::ops::Range<StableRowIndex>,
        with_lines: &mut dyn onlyterm_mux::pane::WithPaneLines,
    ) {
        onlyterm_mux::pane::impl_with_lines_via_get_lines(self, lines, with_lines);
    }

    fn for_each_logical_line_in_stable_range_mut(
        &self,
        lines: std::ops::Range<StableRowIndex>,
        for_line: &mut dyn onlyterm_mux::pane::ForEachPaneLogicalLine,
    ) {
        onlyterm_mux::pane::impl_for_each_logical_line_via_get_logical_lines(self, lines, for_line);
    }

    fn get_logical_lines(
        &self,
        lines: std::ops::Range<StableRowIndex>,
    ) -> Vec<onlyterm_mux::pane::LogicalLine> {
        onlyterm_mux::pane::impl_get_logical_lines_via_get_lines(self, lines)
    }

    fn get_dimensions(&self) -> onlyterm_mux::renderable::RenderableDimensions {
        onlyterm_mux::renderable::RenderableDimensions {
            cols: 80,
            viewport_rows: 24,
            scrollback_rows: 24,
            physical_top: 0,
            scrollback_top: 0,
            dpi: 96,
            pixel_width: 800,
            pixel_height: 600,
            reverse_video: false,
        }
    }

    fn get_title(&self) -> String {
        "fixed".to_string()
    }

    fn send_paste(&self, _text: &str) -> anyhow::Result<()> {
        Ok(())
    }

    fn reader(&self) -> anyhow::Result<Option<Box<dyn std::io::Read + Send>>> {
        Ok(None)
    }

    fn writer(&self) -> parking_lot::MappedMutexGuard<'_, dyn std::io::Write> {
        parking_lot::MutexGuard::map(self.writer.lock(), |w| {
            let w: &mut dyn std::io::Write = w;
            w
        })
    }

    fn resize(&self, _size: onlyterm_term::TerminalSize) -> anyhow::Result<()> {
        Ok(())
    }

    fn key_down(
        &self,
        _key: onlyterm_term::KeyCode,
        _mods: onlyterm_term::KeyModifiers,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn key_up(
        &self,
        _key: onlyterm_term::KeyCode,
        _mods: onlyterm_term::KeyModifiers,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn mouse_event(&self, _event: onlyterm_term::MouseEvent) -> anyhow::Result<()> {
        Ok(())
    }

    fn is_dead(&self) -> bool {
        false
    }

    fn palette(&self) -> onlyterm_term::color::ColorPalette {
        onlyterm_term::color::ColorPalette::default()
    }

    fn domain_id(&self) -> onlyterm_mux::domain::DomainId {
        0
    }

    fn is_mouse_grabbed(&self) -> bool {
        false
    }

    fn is_alt_screen_active(&self) -> bool {
        false
    }

    fn get_current_working_dir(
        &self,
        _policy: onlyterm_mux::pane::CachePolicy,
    ) -> Option<url::Url> {
        None
    }
}

/// A change of keyboard encoding must be enough, on its own, to produce a
/// `GetPaneRenderChangesResponse` -- and that response must carry the new
/// encoding.
///
/// This is the server half of the fix for the "Shift+Enter submits instead of
/// inserting a newline in Codex CLI" bug: negotiating win32-input-mode is a
/// DEC private mode set that need not touch the screen, the cursor, the title
/// or the sequence number, so without explicit change detection here the
/// client would keep believing that nothing was negotiated until some
/// unrelated output happened to force a push.
#[test]
fn keyboard_encoding_change_alone_produces_a_push() {
    use termwiz::escape::csi::KittyKeyboardFlags;
    use termwiz::input::KeyboardEncoding;

    let pane = std::sync::Arc::new(FixedPane::new());
    let pane: std::sync::Arc<dyn onlyterm_mux::pane::Pane> = pane.clone();
    let mut per_pane = per_pane::PerPane::default();

    // The first computation always reports, and carries the *current*
    // encoding -- this is what gives a freshly attached client the state of a
    // protocol negotiated before it attached.
    let first = per_pane
        .compute_changes(&pane, None)
        .expect("the initial computation always reports changes");
    assert_eq!(first.keyboard_encoding, KeyboardEncoding::Xterm);

    // Nothing has changed, so nothing should be pushed.
    assert!(
        per_pane.compute_changes(&pane, None).is_none(),
        "an unchanged pane must not produce a push"
    );

    for encoding in [
        KeyboardEncoding::Win32,
        KeyboardEncoding::Kitty(KittyKeyboardFlags::DISAMBIGUATE_ESCAPE_CODES),
        KeyboardEncoding::Xterm,
    ] {
        *pane
            .downcast_ref::<FixedPane>()
            .unwrap()
            .keyboard_encoding
            .lock() = encoding;

        let resp = per_pane.compute_changes(&pane, None).unwrap_or_else(|| {
            panic!(
                "changing the encoding to {:?} must produce a push",
                encoding
            )
        });
        assert_eq!(
            resp.keyboard_encoding, encoding,
            "the pushed response must carry the new encoding"
        );

        // ...and the change must be latched, so that an unchanged pane goes
        // back to producing no traffic at all.
        assert!(
            per_pane.compute_changes(&pane, None).is_none(),
            "re-reporting the same encoding must not produce a push"
        );
    }
}

fn handler() -> SessionHandler {
    SessionHandler::new(
        PduSender::new(|_| Ok(())),
        PduPolicy::Unrestricted,
        SplitTracker::new(),
    )
}

#[test]
fn the_state_for_a_pane_that_is_not_there_is_not_kept() {
    let mut handler = handler();

    // A request may name any pane at all.
    for pane_id in 0..1000 {
        let _ = handler.per_pane_if(pane_id, || false);
    }

    assert!(handler.per_pane.is_empty());
}

#[test]
fn the_state_for_a_pane_that_is_there_is_kept_and_shared() {
    let mut handler = handler();

    let first = handler.per_pane_if(7, || true);
    let second = handler.per_pane_if(7, || unreachable!("it is kept already"));

    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(handler.per_pane.len(), 1);
}

#[test]
fn the_state_of_a_removed_pane_goes_with_it() {
    let mut handler = handler();
    let before = handler.per_pane_if(7, || true);
    let other = handler.per_pane_if(8, || true);

    handler.forget_pane(7);

    assert_eq!(handler.per_pane.len(), 1);
    let after = handler.per_pane_if(7, || true);
    assert!(!Arc::ptr_eq(&before, &after), "the old state came back");
    assert!(Arc::ptr_eq(&other, &handler.per_pane_if(8, || false)));
}
