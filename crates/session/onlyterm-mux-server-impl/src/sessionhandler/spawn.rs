use super::split_tracker::SplitCompletion;
use anyhow::anyhow;
use onlyterm_codec::*;
use onlyterm_mux::activity::Activity;
use onlyterm_mux::client::ClientId;
use onlyterm_mux::domain::{DomainState, SplitSource};
use onlyterm_mux::Mux;
use std::sync::Arc;

// Dancing around a little bit here; we can't directly spawn_into_main_thread the domain_spawn
// function below because the compiler thinks that all of its locals then need to be Send.
// We need to shimmy through this helper to break that aspect of the compiler flow
// analysis and allow things to compile.
pub(super) fn schedule_domain_spawn_v2<SND>(
    spawn: SpawnV2,
    send_response: SND,
    client_id: Option<Arc<ClientId>>,
) where
    SND: Fn(anyhow::Result<Pdu>) + 'static,
{
    onlyterm_promise::spawn::spawn(async move {
        send_response(domain_spawn_v2(spawn, client_id).await)
    })
    .detach();
}

pub(super) fn schedule_split_pane<SND>(
    split: SplitPane,
    send_response: SND,
    client_id: Option<Arc<ClientId>>,
    completion: SplitCompletion,
    activity: Activity,
) where
    SND: Fn(anyhow::Result<Pdu>) + 'static,
{
    onlyterm_promise::spawn::spawn(async move {
        complete_split(
            split_pane(split, client_id).await,
            completion,
            send_response,
        );
        drop(activity);
    })
    .detach();
}

fn complete_split<SND>(result: anyhow::Result<Pdu>, completion: SplitCompletion, send_response: SND)
where
    SND: FnOnce(anyhow::Result<Pdu>),
{
    drop(completion);
    send_response(result);
}

async fn split_pane(split: SplitPane, client_id: Option<Arc<ClientId>>) -> anyhow::Result<Pdu> {
    Mux::get()
        .run_as(client_id, split_pane_as_client(split))
        .await
}

async fn split_pane_as_client(split: SplitPane) -> anyhow::Result<Pdu> {
    let mux = Mux::get();

    let (_pane_domain_id, window_id, tab_id) = mux
        .resolve_pane_id(split.pane_id)
        .ok_or_else(|| anyhow!("pane_id {} invalid", split.pane_id))?;

    let source = if let Some(move_pane_id) = split.move_pane_id {
        SplitSource::MovePane(move_pane_id)
    } else {
        SplitSource::Spawn {
            command: split.command,
            command_dir: split.command_dir,
        }
    };

    let (pane, size) = mux
        .split_pane(split.pane_id, split.split_request, source, split.domain)
        .await?;

    Ok::<Pdu, anyhow::Error>(Pdu::SpawnResponse(SpawnResponse {
        pane_id: pane.pane_id(),
        tab_id,
        window_id,
        size,
    }))
}

async fn domain_spawn_v2(spawn: SpawnV2, client_id: Option<Arc<ClientId>>) -> anyhow::Result<Pdu> {
    Mux::get()
        .run_as(client_id, domain_spawn_v2_as_client(spawn))
        .await
}

async fn domain_spawn_v2_as_client(spawn: SpawnV2) -> anyhow::Result<Pdu> {
    let mux = Mux::get();

    if spawn.attach {
        let domain = mux.resolve_spawn_tab_domain(None, &spawn.domain)?;

        if domain.state() == DomainState::Detached {
            domain.attach(None).await?;
        }

        let domain_id = domain.domain_id();
        if let Some(pane) = mux.iter_panes().iter().find(|p| p.domain_id() == domain_id) {
            let pane_id = pane.pane_id();
            if let Some((_dom_id, window_id, tab_id)) = mux.resolve_pane_id(pane_id) {
                let size = mux
                    .get_tab(tab_id)
                    .map(|tab| tab.get_size())
                    .unwrap_or_default();
                return Ok(Pdu::SpawnResponse(SpawnResponse {
                    pane_id,
                    tab_id,
                    window_id,
                    size,
                }));
            }
        }
    }

    let (tab, pane, window_id) = mux
        .spawn_tab_or_window(
            spawn.window_id,
            spawn.domain,
            spawn.command,
            spawn.command_dir,
            spawn.size,
            None, // optional current pane_id
            spawn.workspace,
            None, // optional gui window position
        )
        .await?;

    Ok::<Pdu, anyhow::Error>(Pdu::SpawnResponse(SpawnResponse {
        pane_id: pane.pane_id(),
        tab_id: tab.tab_id(),
        window_id,
        size: tab.get_size(),
    }))
}

pub(super) fn schedule_move_pane<SND>(
    request: MovePaneToNewTab,
    send_response: SND,
    client_id: Option<Arc<ClientId>>,
) where
    SND: Fn(anyhow::Result<Pdu>) + 'static,
{
    onlyterm_promise::spawn::spawn(
        async move { send_response(move_pane(request, client_id).await) },
    )
    .detach();
}

async fn move_pane(
    request: MovePaneToNewTab,
    client_id: Option<Arc<ClientId>>,
) -> anyhow::Result<Pdu> {
    Mux::get()
        .run_as(client_id, move_pane_as_client(request))
        .await
}

async fn move_pane_as_client(request: MovePaneToNewTab) -> anyhow::Result<Pdu> {
    let mux = Mux::get();

    let (tab, window_id) = mux
        .move_pane_to_new_tab(
            request.pane_id,
            request.window_id,
            request.workspace_for_new_window,
        )
        .await?;

    Ok::<Pdu, anyhow::Error>(Pdu::MovePaneToNewTabResponse(MovePaneToNewTabResponse {
        tab_id: tab.tab_id(),
        window_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessionhandler::SplitTracker;
    use std::cell::Cell;

    #[test]
    fn split_completion_precedes_its_response() {
        let tracker = SplitTracker::new();
        let completion = tracker.start();
        let sent = Cell::new(false);
        complete_split(Ok(Pdu::UnitResponse(UnitResponse {})), completion, |_| {
            assert_eq!(tracker.active(), 0);
            sent.set(true);
        });
        assert!(sent.get());
    }
}
