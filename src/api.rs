//! The API worker: a background task that owns the PCLI2 client and performs all
//! network work.
//!
//! `PhysnaApiClient` methods take `&mut self`, so exactly one task owns the
//! client. The UI thread talks to it over unbounded channels: it sends
//! [`ApiCommand`]s and folds the resulting [`UiMsg`]s into state. This keeps the
//! UI responsive during network calls and avoids borrow conflicts.

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use uuid::Uuid;

use pcli2::configuration::Configuration;
use pcli2::folder_cache::FolderCache;
use pcli2::folder_hierarchy::FolderHierarchy;
use pcli2::param_utils::resolve_tenant_by_uuid;
use pcli2::physna_v3::{PhysnaApiClient, TryDefault};

use crate::app::AssetRow;

/// A request from the UI thread to the worker.
#[derive(Debug)]
pub enum ApiCommand {
    /// Re-fetch the folder hierarchy from the API (bypassing the cache).
    RefreshTree,
    /// List the assets of a folder. `None` is the tenant root.
    ListAssets(Option<Uuid>),
}

/// A result (or failure) from the worker back to the UI thread.
///
/// Not `Debug`: it carries a `FolderHierarchy`, which does not implement it.
pub enum UiMsg {
    /// Configuration, credentials and tenant resolved successfully.
    InitOk { tenant_name: String, env: String },
    /// The folder hierarchy is ready to render.
    TreeLoaded { hierarchy: FolderHierarchy },
    /// The assets of `folder` are ready. `folder` echoes the request so the UI can
    /// discard a result that no longer matches the selected folder.
    AssetsLoaded {
        folder: Option<Uuid>,
        rows: Vec<AssetRow>,
    },
    /// A fatal or transient failure, with a message fit to show the user.
    Error(String),
}

/// Run the worker until the command channel closes (the UI thread has gone).
pub async fn api_worker(
    mut cmd_rx: UnboundedReceiver<ApiCommand>,
    result_tx: UnboundedSender<UiMsg>,
) {
    // One-time setup: configuration, credentials, tenant, folder tree. Each step
    // can fail before any request is made; report and stop if so.
    let config = match Configuration::load_or_create_default() {
        Ok(config) => config,
        Err(e) => {
            let _ = result_tx.send(UiMsg::Error(format!("Could not load configuration: {e}")));
            return;
        }
    };

    let mut client = match PhysnaApiClient::try_default() {
        Ok(client) => client,
        Err(e) => {
            let _ = result_tx.send(UiMsg::Error(format!(
                "Could not connect to Physna: {e}. \
                 Sign in first with `pcli2 auth login`."
            )));
            return;
        }
    };

    let Some(tenant_uuid) = config.get_active_tenant_uuid() else {
        let _ = result_tx.send(UiMsg::Error(
            "No active tenant is configured. Select one with `pcli2 tenant use`.".to_string(),
        ));
        return;
    };

    let tenant = match resolve_tenant_by_uuid(&mut client, &tenant_uuid).await {
        Ok(tenant) => tenant,
        Err(e) => {
            let _ = result_tx.send(UiMsg::Error(format!(
                "Could not resolve the active tenant: {e}"
            )));
            return;
        }
    };

    let env = config
        .get_active_environment()
        .unwrap_or_else(|| "default".to_string());

    let hierarchy = match FolderCache::get_or_fetch(&mut client, &tenant.uuid).await {
        Ok(hierarchy) => hierarchy,
        Err(e) => {
            let _ = result_tx.send(UiMsg::Error(format!("Could not load the folder tree: {e}")));
            return;
        }
    };

    let _ = result_tx.send(UiMsg::InitOk {
        tenant_name: tenant.name.clone(),
        env,
    });
    let _ = result_tx.send(UiMsg::TreeLoaded { hierarchy });

    // Command loop.
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            ApiCommand::RefreshTree => {
                let outcome = FolderCache::refresh(&mut client, &tenant.uuid).await;
                match outcome {
                    Ok(hierarchy) => {
                        let _ = result_tx.send(UiMsg::TreeLoaded { hierarchy });
                    }
                    Err(e) => {
                        let _ = result_tx.send(UiMsg::Error(format!(
                            "Could not refresh the folder tree: {e}"
                        )));
                    }
                }
            }
            ApiCommand::ListAssets(folder) => {
                let outcome = client
                    .list_assets_by_parent_folder_uuid(&tenant.uuid, folder.as_ref())
                    .await;
                match outcome {
                    Ok(list) => {
                        // Ordering is the UI's concern (the user can sort on any
                        // column), so the worker only maps the raw fields.
                        let rows: Vec<AssetRow> = list
                            .iter()
                            .map(|asset| AssetRow {
                                name: asset.name(),
                                uuid: asset.uuid().to_string(),
                                is_assembly: asset.is_assembly(),
                                extension: crate::app::file_extension(&asset.name()),
                                status: asset.normalized_processing_status(),
                                created_at: asset.created_at().cloned(),
                                updated_at: asset.updated_at().cloned(),
                            })
                            .collect();
                        let _ = result_tx.send(UiMsg::AssetsLoaded { folder, rows });
                    }
                    Err(e) => {
                        let _ = result_tx.send(UiMsg::Error(format!("Could not list assets: {e}")));
                    }
                }
            }
        }
    }
}
