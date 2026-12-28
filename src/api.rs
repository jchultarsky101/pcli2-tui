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
use pcli2::keyring::Keyring;
use pcli2::model::{Asset, Tenant};
use pcli2::param_utils::resolve_tenant_by_uuid;
use pcli2::physna_v3::{PhysnaApiClient, TryDefault};

use crate::app::{AssetRow, SearchRow, TenantRow};

/// How many matches a search collects at most — the CLI's own default. The
/// results window says `(more)` when the limit cut the set short.
const SEARCH_LIMIT: usize = 100;

/// A request from the UI thread to the worker.
#[derive(Debug)]
pub enum ApiCommand {
    /// Re-fetch the folder hierarchy from the API (bypassing the cache).
    RefreshTree,
    /// List the assets of a folder. `None` is the tenant root.
    ListAssets(Option<Uuid>),
    /// Text-search the whole tenant for assets matching `query`.
    Search { query: String },
    /// Geometrically search the whole tenant for parts similar to `asset_uuid`
    /// — every asset whose similarity to it is at least `threshold` percent.
    GeometricSearch { asset_uuid: Uuid, threshold: f64 },
    /// List the tenants of a (possibly non-active) environment, for the
    /// environment picker. The worker builds a throwaway client for that
    /// environment; the active session is untouched.
    ListTenantsForEnv(String),
    /// Make `env` the active environment and `tenant_uuid` its active tenant,
    /// write both to the configuration file, and reconnect to the new
    /// selection. The name/display are echoed back so the write needs no extra
    /// round trip.
    SwitchTo {
        env: String,
        tenant_uuid: Uuid,
        tenant_name: String,
        tenant_display: String,
    },
}

/// What failed. The UI uses this to name the failure ("Listing assets
/// failed"), pick the retry command, and mark the pane that could not load.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorOperation {
    /// Configuration, credentials, or the active tenant could not be resolved.
    Connecting,
    /// The initial folder tree could not be loaded.
    LoadingTree,
    /// A tree refresh (`r`) failed.
    RefreshingTree,
    /// An asset listing failed.
    ListingAssets,
    /// A text search failed.
    Searching,
    /// A geometric search failed.
    GeometricSearching,
    /// Switching the active environment or tenant failed.
    Switching,
}

impl ErrorOperation {
    /// The friendly name shown in the header chip and the error overlay.
    pub fn label(self) -> &'static str {
        match self {
            ErrorOperation::Connecting => "Connecting",
            ErrorOperation::LoadingTree => "Loading tree",
            ErrorOperation::RefreshingTree => "Refreshing tree",
            ErrorOperation::ListingAssets => "Listing assets",
            ErrorOperation::Searching => "Searching",
            ErrorOperation::GeometricSearching => "Geometric search",
            ErrorOperation::Switching => "Switching",
        }
    }

    /// True when the failure is part of the startup sequence. Retrying a
    /// startup failure re-runs the whole sequence (the worker keeps the
    /// client-creation steps in one place, so a retry is always safe).
    pub fn is_startup(self) -> bool {
        matches!(
            self,
            ErrorOperation::Connecting | ErrorOperation::LoadingTree
        )
    }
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
    /// The search results are ready, in the API's relevance order. `query`
    /// echoes the request so the UI can discard a result that no longer
    /// matches the query on screen. `truncated` is true when the limit cut
    /// the result set short (more matches were available from the endpoint).
    SearchResults {
        query: String,
        rows: Vec<SearchRow>,
        truncated: bool,
    },
    /// The geometric results are ready. `asset_uuid` and `threshold` echo the
    /// request so the UI can discard a result that no longer matches the
    /// reference on screen. Every row carries its similarity percentage.
    GeometricResults {
        asset_uuid: Uuid,
        threshold: f64,
        rows: Vec<SearchRow>,
    },
    /// A failure, with the operation that failed and a message fit to show the
    /// user. The UI names the failure, offers a retry, and marks the pane.
    Error {
        operation: ErrorOperation,
        message: String,
    },
    /// The tenants of `env` are ready for the environment picker. `env` echoes
    /// the request so the UI can discard a result that no longer matches the
    /// environment on screen.
    TenantsForEnv {
        env: String,
        tenants: Vec<TenantRow>,
    },
    /// Listing the tenants of `env` failed. The picker shows the message in
    /// place of the list rather than opening the error overlay over it.
    TenantsForEnvFailed { env: String, message: String },
    /// The startup sequence found no active tenant to connect to. The UI opens
    /// the environment picker so a tenant can be chosen right away.
    NeedTenant,
}

/// Everything the command loop needs after a successful startup.
struct Session {
    client: PhysnaApiClient,
    tenant_uuid: Uuid,
}

/// What ended the command loop. `Closed` is the UI thread going away; the
/// worker is done. `Reconnect` is an environment switch: the configuration now
/// names a new selection, so the startup sequence runs again to build a fresh
/// session for it.
enum LoopOutcome {
    Closed,
    Reconnect,
}

/// Run the worker until the command channel closes (the UI thread has gone).
///
/// The startup sequence (configuration, credentials, tenant, folder tree) is
/// retryable: when it fails, the worker reports the failure and waits for a
/// command before running it again. That lets a network blip, or signing in
/// with `pcli2 auth login` in another shell, recover without restarting the
/// TUI. The environment picker's commands (listing an environment's tenants,
/// switching) are handled even while startup has not succeeded — they need no
/// session — and a switch reconnects with the new selection.
pub async fn api_worker(
    mut cmd_rx: UnboundedReceiver<ApiCommand>,
    result_tx: UnboundedSender<UiMsg>,
) {
    loop {
        match run_startup(&result_tx).await {
            Ok(session) => {
                // The command loop runs until the channel closes (the UI thread
                // has gone) or a switch asks for a reconnect.
                match command_loop(session, &mut cmd_rx, &result_tx).await {
                    LoopOutcome::Closed => return,
                    LoopOutcome::Reconnect => continue,
                }
            }
            Err(()) => {
                // The failure was reported. The picker's commands need no
                // session — listing an environment's tenants builds a
                // throwaway client, and a switch writes the configuration and
                // reconnects — so they are handled here; anything else retries
                // the startup from the top.
                loop {
                    match cmd_rx.recv().await {
                        Some(ApiCommand::ListTenantsForEnv(env)) => {
                            list_tenants_for_env(&env, &result_tx).await;
                            // Startup is still needed: keep waiting.
                        }
                        Some(ApiCommand::SwitchTo {
                            env,
                            tenant_uuid,
                            tenant_name,
                            tenant_display,
                        }) => {
                            match write_switch(&env, tenant_uuid, &tenant_name, &tenant_display) {
                                // The selection is on disk: reconnect with it.
                                Ok(()) => break,
                                Err(message) => {
                                    let _ = result_tx.send(UiMsg::Error {
                                        operation: ErrorOperation::Switching,
                                        message,
                                    });
                                    // Keep waiting: nothing was written.
                                }
                            }
                        }
                        Some(_) => break,
                        None => return,
                    }
                }
                continue;
            }
        }
    }
}

/// The one-time startup sequence: configuration, credentials, tenant, folder
/// tree. On success it sends [`UiMsg::InitOk`] and [`UiMsg::TreeLoaded`] and
/// returns the session; on failure it sends [`UiMsg::Error`] and returns
/// `Err`.
async fn run_startup(result_tx: &UnboundedSender<UiMsg>) -> Result<Session, ()> {
    let config = match Configuration::load_or_create_default() {
        Ok(config) => config,
        Err(e) => {
            let _ = result_tx.send(UiMsg::Error {
                operation: ErrorOperation::Connecting,
                message: format!("Could not load configuration: {e}"),
            });
            return Err(());
        }
    };

    let mut client = match PhysnaApiClient::try_default() {
        Ok(client) => client,
        Err(e) => {
            let _ = result_tx.send(UiMsg::Error {
                operation: ErrorOperation::Connecting,
                message: format!(
                    "Could not connect to Physna: {e}. \
                     Sign in first with `pcli2 auth login`."
                ),
            });
            return Err(());
        }
    };

    let Some(tenant_uuid) = config.get_active_tenant_uuid() else {
        // No tenant to connect to: rather than an error the user has to read
        // and retry past, ask the UI to open the environment picker so a
        // tenant can be chosen right away.
        let _ = result_tx.send(UiMsg::NeedTenant);
        return Err(());
    };

    let tenant = match resolve_tenant_by_uuid(&mut client, &tenant_uuid).await {
        Ok(tenant) => tenant,
        Err(e) => {
            let _ = result_tx.send(UiMsg::Error {
                operation: ErrorOperation::Connecting,
                message: format!("Could not resolve the active tenant: {e}"),
            });
            return Err(());
        }
    };

    let env = config
        .get_active_environment()
        .unwrap_or_else(|| "default".to_string());

    let hierarchy = match FolderCache::get_or_fetch(&mut client, &tenant.uuid).await {
        Ok(hierarchy) => hierarchy,
        Err(e) => {
            let _ = result_tx.send(UiMsg::Error {
                operation: ErrorOperation::LoadingTree,
                message: format!("Could not load the folder tree: {e}"),
            });
            return Err(());
        }
    };

    let _ = result_tx.send(UiMsg::InitOk {
        tenant_name: tenant.name.clone(),
        env,
    });
    let _ = result_tx.send(UiMsg::TreeLoaded { hierarchy });

    Ok(Session {
        client,
        tenant_uuid: tenant.uuid,
    })
}

/// The command loop, reached once the startup sequence has succeeded. It
/// returns when the channel closes ([`LoopOutcome::Closed`]) or an environment
/// switch has been written to the configuration and asks for a reconnect
/// ([`LoopOutcome::Reconnect`]).
async fn command_loop(
    session: Session,
    cmd_rx: &mut UnboundedReceiver<ApiCommand>,
    result_tx: &UnboundedSender<UiMsg>,
) -> LoopOutcome {
    let Session {
        mut client,
        tenant_uuid,
    } = session;
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            ApiCommand::RefreshTree => {
                let outcome = FolderCache::refresh(&mut client, &tenant_uuid).await;
                match outcome {
                    Ok(hierarchy) => {
                        let _ = result_tx.send(UiMsg::TreeLoaded { hierarchy });
                    }
                    Err(e) => {
                        let _ = result_tx.send(UiMsg::Error {
                            operation: ErrorOperation::RefreshingTree,
                            message: format!("Could not refresh the folder tree: {e}"),
                        });
                    }
                }
            }
            ApiCommand::ListAssets(folder) => {
                let outcome = client
                    .list_assets_by_parent_folder_uuid(&tenant_uuid, folder.as_ref())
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
                        let _ = result_tx.send(UiMsg::Error {
                            operation: ErrorOperation::ListingAssets,
                            message: format!("Could not list assets: {e}"),
                        });
                    }
                }
            }
            ApiCommand::Search { query } => {
                // The query goes through as typed; the CLI's quote-wrapping is
                // its own exact-match convention, not part of the API's
                // contract.
                let outcome = client.text_search(&tenant_uuid, &query, SEARCH_LIMIT).await;
                match outcome {
                    Ok((response, truncated)) => {
                        // Each match carries an AssetResponse; the same
                        // conversion the folder listing relies on maps it onto
                        // the fields the grid shows (name from the path, state
                        // as the processing status, and so on).
                        let rows: Vec<SearchRow> = response
                            .matches
                            .iter()
                            .map(|text_match| {
                                let asset: Asset = (&text_match.asset).into();
                                let name = asset.name();
                                SearchRow {
                                    name: name.clone(),
                                    uuid: asset.uuid().to_string(),
                                    path: asset.path(),
                                    is_assembly: asset.is_assembly(),
                                    extension: crate::app::file_extension(&name),
                                    status: asset.normalized_processing_status(),
                                    created_at: asset.created_at().cloned(),
                                    updated_at: asset.updated_at().cloned(),
                                    // A text match carries no similarity.
                                    similarity: None,
                                }
                            })
                            .collect();
                        let _ = result_tx.send(UiMsg::SearchResults {
                            query,
                            rows,
                            truncated,
                        });
                    }
                    Err(e) => {
                        let _ = result_tx.send(UiMsg::Error {
                            operation: ErrorOperation::Searching,
                            message: format!("Could not search the tenant: {e}"),
                        });
                    }
                }
            }
            ApiCommand::GeometricSearch {
                asset_uuid,
                threshold,
            } => {
                // The empty folder list searches the whole tenant, the same
                // scope the CLI's geometric match uses.
                let outcome = client
                    .geometric_search(&tenant_uuid, &asset_uuid, threshold, &[])
                    .await;
                match outcome {
                    Ok(response) => {
                        // Each match carries the same AssetResponse a text
                        // match does, plus its similarity percentage; the same
                        // conversion maps it onto the fields the grid shows.
                        let rows: Vec<SearchRow> = response
                            .matches
                            .iter()
                            .map(|geo_match| {
                                let asset: Asset = (&geo_match.asset).into();
                                let name = asset.name();
                                SearchRow {
                                    name: name.clone(),
                                    uuid: asset.uuid().to_string(),
                                    path: asset.path(),
                                    is_assembly: asset.is_assembly(),
                                    extension: crate::app::file_extension(&name),
                                    status: asset.normalized_processing_status(),
                                    created_at: asset.created_at().cloned(),
                                    updated_at: asset.updated_at().cloned(),
                                    similarity: Some(geo_match.match_percentage),
                                }
                            })
                            .collect();
                        let _ = result_tx.send(UiMsg::GeometricResults {
                            asset_uuid,
                            threshold,
                            rows,
                        });
                    }
                    Err(e) => {
                        let _ = result_tx.send(UiMsg::Error {
                            operation: ErrorOperation::GeometricSearching,
                            message: format!("Could not search for similar parts: {e}"),
                        });
                    }
                }
            }
            ApiCommand::ListTenantsForEnv(env) => {
                list_tenants_for_env(&env, result_tx).await;
            }
            ApiCommand::SwitchTo {
                env,
                tenant_uuid,
                tenant_name,
                tenant_display,
            } => {
                // Write the new selection to the configuration, then reconnect
                // with it: the startup sequence reads the configuration back,
                // so a switch is always a fresh, fully-resolved session.
                match write_switch(&env, tenant_uuid, &tenant_name, &tenant_display) {
                    Ok(()) => return LoopOutcome::Reconnect,
                    Err(message) => {
                        let _ = result_tx.send(UiMsg::Error {
                            operation: ErrorOperation::Switching,
                            message,
                        });
                    }
                }
            }
        }
    }
    LoopOutcome::Closed
}

/// List the tenants of `env` for the picker and report them, succeeding or
/// failing on the channel. The active session is untouched.
async fn list_tenants_for_env(env: &str, result_tx: &UnboundedSender<UiMsg>) {
    match fetch_tenants_for_env(env).await {
        Ok(tenants) => {
            let _ = result_tx.send(UiMsg::TenantsForEnv {
                env: env.to_string(),
                tenants,
            });
        }
        Err(message) => {
            let _ = result_tx.send(UiMsg::TenantsForEnvFailed {
                env: env.to_string(),
                message,
            });
        }
    }
}

/// Build a client for `env` and list the tenants the user can use there.
///
/// The client is environment-specific: its base URL comes from the environment
/// and its credentials from that environment's keyring entry. The configuration
/// is only mutated in memory — the active environment is set to `env` so the
/// client reads `env`'s URLs — and nothing is written to disk. Tenants the user
/// is not enabled in are left out: the picker is a selection surface, and a
/// tenant that cannot be switched to does not belong in it.
async fn fetch_tenants_for_env(env: &str) -> Result<Vec<TenantRow>, String> {
    let mut config =
        Configuration::load_default().map_err(|e| format!("Could not load configuration: {e}"))?;
    config
        .set_active_environment(env)
        .map_err(|e| format!("{e}"))?;
    let client = PhysnaApiClient::new_with_configuration_and_environment(&config, env.to_string());

    let mut keyring = Keyring::default();
    let (access_token, client_id, client_secret) = keyring
        .get_environment_credentials(env)
        .map_err(|e| format!("Could not read the '{env}' credentials: {e}"))?;
    let Some(access_token) = access_token else {
        return Err(format!(
            "Not signed in to '{env}'. Sign in with `pcli2 auth login` first."
        ));
    };

    let mut client = client.with_access_token(access_token);
    if let (Some(client_id), Some(client_secret)) = (client_id, client_secret) {
        client = client.with_client_credentials(client_id, client_secret);
    }

    let settings = client
        .list_tenants()
        .await
        .map_err(|e| format!("Could not list the tenants of '{env}': {e}"))?;
    Ok(settings
        .into_iter()
        .filter(|setting| setting.user_enabled)
        .map(|setting| TenantRow {
            uuid: setting.tenant_uuid,
            name: setting.tenant_short_name,
            display: setting.tenant_display_name,
        })
        .collect())
}

/// Make `env` the active environment and `tenant_uuid` its active tenant, and
/// write both to the configuration file.
///
/// The write is PCLI2's own atomic save, so what the file names afterwards is
/// what `pcli2` uses next. The name and display come from the picker's own
/// listing; the selection itself is the UUID.
fn write_switch(
    env: &str,
    tenant_uuid: Uuid,
    tenant_name: &str,
    tenant_display: &str,
) -> Result<(), String> {
    let mut config =
        Configuration::load_default().map_err(|e| format!("Could not load configuration: {e}"))?;
    config
        .set_active_environment(env)
        .map_err(|e| format!("{e}"))?;
    let tenant = Tenant {
        uuid: tenant_uuid,
        name: tenant_name.to_string(),
        description: tenant_display.to_string(),
    };
    config.set_active_tenant(&tenant);
    config
        .save_to_default()
        .map_err(|e| format!("Could not save the configuration: {e}"))?;
    Ok(())
}
