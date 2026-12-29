//! The API worker: a background task that owns the PCLI2 client and performs all
//! network work.
//!
//! `PhysnaApiClient` methods take `&mut self`, so exactly one task owns the
//! client. The UI thread talks to it over unbounded channels: it sends
//! [`ApiCommand`]s and folds the resulting [`UiMsg`]s into state. This keeps the
//! UI responsive during network calls and avoids borrow conflicts.

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use uuid::Uuid;

use pcli2::actions::utils::{asset_path_for, canonical_folder_path};
use pcli2::auth::AuthClient;
use pcli2::configuration::{Configuration, EnvironmentConfig};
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
    /// Add a new environment to the configuration file. The UI has validated
    /// the fields; the worker writes them through PCLI2's own atomic save.
    AddEnvironment {
        name: String,
        api_base_url: String,
        ui_base_url: String,
        auth_base_url: String,
    },
    /// Remove an environment from the configuration file. PCLI2 clears the
    /// active environment when the removed one was it.
    RemoveEnvironment(String),
    /// Download the asset `uuid` to `dest`. `name` is the asset's name, passed
    /// along so the worker can name the thing it downloads in error messages.
    /// The worker streams the file to disk (PCLI2's own download), so a large
    /// model is never held in memory.
    DownloadAsset {
        uuid: String,
        name: String,
        dest: std::path::PathBuf,
    },
    /// Upload `file_path` into the folder `folder_uuid`. The worker resolves the
    /// folder's canonical path with PCLI2's own helper (the same one the CLI's
    /// create command uses) and builds the asset path from it, so the asset
    /// lands exactly where the CLI would have put it.
    UploadAsset {
        file_path: std::path::PathBuf,
        folder_uuid: Uuid,
    },
    /// Sign in to `env` — the active environment when it is `None`: exchange
    /// `client_id`/`client_secret` for an access token and store all three in
    /// the credential store — the same steps `pcli2 auth login` performs, in
    /// the same order. On success the worker reconnects with the fresh
    /// credentials; on failure the sign-in modal stays open with the message.
    /// `env` is the environment the modal names, which the picker may set to a
    /// non-active one.
    SignIn {
        client_id: String,
        client_secret: String,
        env: Option<String>,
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
    /// Adding an environment to the configuration failed.
    AddingEnvironment,
    /// Removing an environment from the configuration failed.
    RemovingEnvironment,
    /// Downloading an asset's file failed.
    Downloading,
    /// Uploading a file as a new asset failed.
    Uploading,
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
            ErrorOperation::AddingEnvironment => "Adding environment",
            ErrorOperation::RemovingEnvironment => "Removing environment",
            ErrorOperation::Downloading => "Downloading",
            ErrorOperation::Uploading => "Uploading",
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
    /// An environment was added to the configuration. `name` is the new one;
    /// the UI refreshes the picker's list and puts it under the cursor.
    EnvironmentAdded { name: String },
    /// An environment was removed from the configuration. `name` is the one
    /// that is gone; `was_active` is whether it was the active environment —
    /// whose removal clears the active selection (PCLI2 clears the environment,
    /// the worker also clears the remembered tenant) and asks for a reconnect.
    /// The UI refreshes the picker's list either way.
    EnvironmentRemoved { name: String, was_active: bool },
    /// An asset was downloaded to `dest`. `name` is the asset's name and
    /// `bytes` the size written, so the status line can name both.
    Downloaded {
        name: String,
        dest: std::path::PathBuf,
        bytes: u64,
    },
    /// A file was uploaded as a new asset. `folder` echoes the request so the
    /// UI can discard a result that no longer matches the open folder; `name`
    /// and `asset_path` name what landed and where.
    Uploaded {
        folder: Option<Uuid>,
        name: String,
        asset_path: String,
    },
    /// The startup sequence could not build a client: the credentials are
    /// missing or were refused. The sign-in modal is the remedy, so the UI
    /// opens it by itself rather than raising an error to retry past.
    /// `reason` is the raw failure and `env` the environment to sign in to.
    SignInRequired { reason: String, env: String },
    /// The environment picker's tenant listing found no stored credentials for
    /// `env`. The UI opens the sign-in modal over the picker's lists.
    TenantListNeedsSignIn { env: String },
    /// The sign-in succeeded: the credentials and a fresh token are stored for
    /// `env`, and the worker is reconnecting with them.
    SignedIn { env: String },
    /// The sign-in failed — the auth server refused the credentials, or the
    /// credential store could not be written. The modal stays open with
    /// `message`.
    SignInFailed { message: String },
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
/// from the TUI when the credentials are missing or were refused, recover
/// without restarting. The environment picker's commands (listing an
/// environment's tenants, switching) and a sign-in are handled even while
/// startup has not succeeded — they need no session — and a switch or a
/// sign-in reconnects with the fresh selection.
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
                        Some(ApiCommand::AddEnvironment {
                            name,
                            api_base_url,
                            ui_base_url,
                            auth_base_url,
                        }) => {
                            match write_add_environment(
                                &name,
                                &api_base_url,
                                &ui_base_url,
                                &auth_base_url,
                            ) {
                                Ok(()) => {
                                    let _ = result_tx.send(UiMsg::EnvironmentAdded { name });
                                }
                                Err(message) => {
                                    let _ = result_tx.send(UiMsg::Error {
                                        operation: ErrorOperation::AddingEnvironment,
                                        message,
                                    });
                                }
                            }
                            // Startup is still needed: keep waiting.
                        }
                        Some(ApiCommand::RemoveEnvironment(name)) => {
                            match write_remove_environment(&name) {
                                Ok(was_active) => {
                                    let _ = result_tx
                                        .send(UiMsg::EnvironmentRemoved { name, was_active });
                                }
                                Err(message) => {
                                    let _ = result_tx.send(UiMsg::Error {
                                        operation: ErrorOperation::RemovingEnvironment,
                                        message,
                                    });
                                }
                            }
                            // Startup is still needed: keep waiting.
                        }
                        Some(ApiCommand::SignIn {
                            client_id,
                            client_secret,
                            env,
                        }) => {
                            // The credentials are stored; reconnect with
                            // them by running the startup again. A failure
                            // keeps the modal open and the wait going.
                            match perform_sign_in(&client_id, &client_secret, env.as_deref()).await
                            {
                                Ok(signed_in_env) => {
                                    let _ = result_tx.send(UiMsg::SignedIn { env: signed_in_env });
                                    break;
                                }
                                Err(message) => {
                                    let _ = result_tx.send(UiMsg::SignInFailed { message });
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

    // No tenant to connect to: rather than an error the user has to read and
    // retry past, ask the UI to open the environment picker so a tenant can be
    // chosen right away. This is checked before the client is built — a
    // configuration with no active tenant (for instance, right after the active
    // environment was removed) has nothing to connect to, and building a client
    // for it would only fail with a misleading connection error.
    let Some(tenant_uuid) = config.get_active_tenant_uuid() else {
        let _ = result_tx.send(UiMsg::NeedTenant);
        return Err(());
    };

    let mut client = match PhysnaApiClient::try_default() {
        Ok(client) => client,
        Err(e) => {
            // The credentials are missing or were refused. The sign-in modal is
            // the remedy, so the UI opens it by itself: this is not an error
            // to retry past.
            let env = config
                .get_active_environment()
                .unwrap_or_else(|| "default".to_string());
            let _ = result_tx.send(UiMsg::SignInRequired {
                reason: format!("Could not connect to Physna: {e}"),
                env,
            });
            return Err(());
        }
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

/// The next command to run, skipping folder listings that a later one has
/// already replaced: clicking through several folders queues a listing for
/// each, but only the last is still wanted. Only listings queued back to back
/// are skipped, so every other command keeps its place. `pending` holds the
/// command that ended such a run until the next call.
async fn next_command(
    cmd_rx: &mut UnboundedReceiver<ApiCommand>,
    pending: &mut Option<ApiCommand>,
) -> Option<ApiCommand> {
    let mut cmd = match pending.take() {
        Some(cmd) => cmd,
        None => cmd_rx.recv().await?,
    };
    while matches!(cmd, ApiCommand::ListAssets(_)) {
        match cmd_rx.try_recv() {
            Ok(next @ ApiCommand::ListAssets(_)) => cmd = next,
            Ok(next) => {
                *pending = Some(next);
                break;
            }
            Err(_) => break,
        }
    }
    Some(cmd)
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
    let mut pending = None;
    while let Some(cmd) = next_command(cmd_rx, &mut pending).await {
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
            ApiCommand::AddEnvironment {
                name,
                api_base_url,
                ui_base_url,
                auth_base_url,
            } => {
                // Adding an environment does not touch the session: write it,
                // report it, and keep serving the current one.
                match write_add_environment(&name, &api_base_url, &ui_base_url, &auth_base_url) {
                    Ok(()) => {
                        let _ = result_tx.send(UiMsg::EnvironmentAdded { name });
                    }
                    Err(message) => {
                        let _ = result_tx.send(UiMsg::Error {
                            operation: ErrorOperation::AddingEnvironment,
                            message,
                        });
                    }
                }
            }
            ApiCommand::RemoveEnvironment(name) => {
                match write_remove_environment(&name) {
                    Ok(was_active) => {
                        let _ = result_tx.send(UiMsg::EnvironmentRemoved { name, was_active });
                        if was_active {
                            // The session pointed at a removed environment:
                            // reconnect so the startup re-resolves the
                            // selection (opening the picker when there is no
                            // tenant left to connect to).
                            return LoopOutcome::Reconnect;
                        }
                    }
                    Err(message) => {
                        let _ = result_tx.send(UiMsg::Error {
                            operation: ErrorOperation::RemovingEnvironment,
                            message,
                        });
                    }
                }
            }
            ApiCommand::DownloadAsset { uuid, name, dest } => {
                // PCLI2's own download: it streams the file to disk through a
                // temporary file and renames it into place only once it has
                // arrived whole, so a large model is never held in memory and
                // an interrupted transfer never leaves a truncated file under
                // the final name.
                let tenant_id = tenant_uuid.to_string();
                match client
                    .download_asset_to_file(&tenant_id, &uuid, Some(name.as_str()), &dest)
                    .await
                {
                    Ok(bytes) => {
                        let _ = result_tx.send(UiMsg::Downloaded { name, dest, bytes });
                    }
                    Err(e) => {
                        let _ = result_tx.send(UiMsg::Error {
                            operation: ErrorOperation::Downloading,
                            message: format!("Could not download {name}: {e}"),
                        });
                    }
                }
            }
            ApiCommand::UploadAsset {
                file_path,
                folder_uuid,
            } => {
                // The folder's canonical path, resolved with the same helper
                // the CLI's create command uses — so the asset lands exactly
                // where the CLI would have put it. The folder tree is already
                // cached, so this reads the cache rather than refetching. A
                // folder with no unique path is refused here, before anything
                // is uploaded, rather than guessed at.
                let folder_path =
                    match canonical_folder_path(&mut client, &tenant_uuid, &folder_uuid).await {
                        Ok(path) => path,
                        Err(e) => {
                            let _ = result_tx.send(UiMsg::Error {
                                operation: ErrorOperation::Uploading,
                                message: format!(
                                    "Could not resolve the folder to upload into: {e}"
                                ),
                            });
                            continue;
                        }
                    };
                let Some(file_name) = file_path.file_name() else {
                    let _ = result_tx.send(UiMsg::Error {
                        operation: ErrorOperation::Uploading,
                        message: "The file to upload has no name.".to_string(),
                    });
                    continue;
                };
                let file_name = file_name.to_string_lossy().into_owned();
                let asset_path = asset_path_for(&folder_path, &file_name);
                match client
                    .create_asset(&tenant_uuid, &file_path, &asset_path, &folder_uuid)
                    .await
                {
                    Ok(asset) => {
                        let _ = result_tx.send(UiMsg::Uploaded {
                            folder: Some(folder_uuid),
                            name: asset.name().to_string(),
                            asset_path,
                        });
                    }
                    Err(e) => {
                        let _ = result_tx.send(UiMsg::Error {
                            operation: ErrorOperation::Uploading,
                            message: format!("Could not upload {file_name}: {e}"),
                        });
                    }
                }
            }
            ApiCommand::SignIn {
                client_id,
                client_secret,
                env,
            } => {
                // A sign-in during a session rebuilds the client from the
                // store: the credentials on disk may have been rotated, and
                // the session's in-memory copy is then stale.
                match perform_sign_in(&client_id, &client_secret, env.as_deref()).await {
                    Ok(env) => {
                        let _ = result_tx.send(UiMsg::SignedIn { env });
                        return LoopOutcome::Reconnect;
                    }
                    Err(message) => {
                        let _ = result_tx.send(UiMsg::SignInFailed { message });
                    }
                }
            }
        }
    }
    LoopOutcome::Closed
}

/// List the tenants of `env` for the picker and report them, succeeding or
/// failing on the channel. The active session is untouched. An environment
/// with no stored credentials is not a failure to show as a message: the
/// sign-in modal is the remedy, so the channel is told to open it.
async fn list_tenants_for_env(env: &str, result_tx: &UnboundedSender<UiMsg>) {
    match fetch_tenants_for_env(env).await {
        Ok(tenants) => {
            let _ = result_tx.send(UiMsg::TenantsForEnv {
                env: env.to_string(),
                tenants,
            });
        }
        Err(TenantListFailure::NeedsSignIn) => {
            let _ = result_tx.send(UiMsg::TenantListNeedsSignIn {
                env: env.to_string(),
            });
        }
        Err(TenantListFailure::Failed(message)) => {
            let _ = result_tx.send(UiMsg::TenantsForEnvFailed {
                env: env.to_string(),
                message,
            });
        }
    }
}

/// Why a tenant listing failed.
enum TenantListFailure {
    /// The environment has no stored access token: signing in is the remedy.
    NeedsSignIn,
    /// Anything else, with a message fit to show the user.
    Failed(String),
}

/// Build a client for `env` and list the tenants the user can use there.
///
/// The client is environment-specific: its base URL comes from the environment
/// and its credentials from that environment's keyring entry. The configuration
/// is only mutated in memory — the active environment is set to `env` so the
/// client reads `env`'s URLs — and nothing is written to disk. Tenants the user
/// is not enabled in are left out: the picker is a selection surface, and a
/// tenant that cannot be switched to does not belong in it.
async fn fetch_tenants_for_env(env: &str) -> Result<Vec<TenantRow>, TenantListFailure> {
    let mut config = Configuration::load_default()
        .map_err(|e| TenantListFailure::Failed(format!("Could not load configuration: {e}")))?;
    config
        .set_active_environment(env)
        .map_err(|e| TenantListFailure::Failed(format!("{e}")))?;
    let client = PhysnaApiClient::new_with_configuration_and_environment(&config, env.to_string());

    let mut keyring = Keyring::default();
    let (access_token, client_id, client_secret) =
        keyring.get_environment_credentials(env).map_err(|e| {
            TenantListFailure::Failed(format!("Could not read the '{env}' credentials: {e}"))
        })?;
    let Some(access_token) = access_token else {
        return Err(TenantListFailure::NeedsSignIn);
    };

    let mut client = client.with_access_token(access_token);
    if let (Some(client_id), Some(client_secret)) = (client_id, client_secret) {
        client = client.with_client_credentials(client_id, client_secret);
    }

    let settings = client.list_tenants().await.map_err(|e| {
        TenantListFailure::Failed(format!("Could not list the tenants of '{env}': {e}"))
    })?;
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

/// Add a new environment to the configuration file.
///
/// The fields come validated from the add wizard; the worker still checks the
/// name is not taken (the configuration on disk is the authority at write
/// time, and another process — a `pcli2` run in another shell — may have added
/// one since the picker read it). The new environment is not made active: the
/// picker puts it under the cursor, and switching to it is a deliberate Enter.
fn write_add_environment(
    name: &str,
    api_base_url: &str,
    ui_base_url: &str,
    auth_base_url: &str,
) -> Result<(), String> {
    let mut config =
        Configuration::load_default().map_err(|e| format!("Could not load configuration: {e}"))?;
    if config.has_environment(name) {
        return Err(format!("An environment named '{name}' already exists."));
    }
    let environment = EnvironmentConfig {
        api_base_url: api_base_url.to_string(),
        ui_base_url: ui_base_url.to_string(),
        auth_base_url: auth_base_url.to_string(),
        active_tenant_uuid: None,
    };
    config.add_environment(name.to_string(), environment);
    config
        .save_to_default()
        .map_err(|e| format!("Could not save the configuration: {e}"))?;
    Ok(())
}

/// Remove an environment from the configuration file, and report whether it
/// was the active one.
///
/// PCLI2 clears the active environment when the removed one was it; the worker
/// also clears the remembered tenant, so the removed environment's tenant
/// cannot come back as a stale top-level fallback on the next startup. The
/// write is PCLI2's own atomic save.
fn write_remove_environment(name: &str) -> Result<bool, String> {
    let mut config =
        Configuration::load_default().map_err(|e| format!("Could not load configuration: {e}"))?;
    let was_active = config.get_active_environment().as_deref() == Some(name);
    config
        .remove_environment(name)
        .map_err(|e| format!("{e}"))?;
    if was_active {
        config.clear_active_tenant();
    }
    config
        .save_to_default()
        .map_err(|e| format!("Could not save the configuration: {e}"))?;
    Ok(was_active)
}

/// Sign in to `env` — or the active environment when it is `None`: exchange
/// the client credentials for an access token and store all three in the
/// credential store. These are the same steps `pcli2 auth login` performs, in
/// the same order — the credentials are only stored once the auth server has
/// accepted them, so a mistyped secret never replaces a working one. Returns
/// the environment signed in to.
///
/// The environment the picker is signing in to need not be the active one: the
/// in-memory configuration is pointed at it (so the auth client reads its auth
/// URL) without anything being written to disk.
async fn perform_sign_in(
    client_id: &str,
    client_secret: &str,
    env: Option<&str>,
) -> Result<String, String> {
    let mut config =
        Configuration::load_default().map_err(|e| format!("Could not load configuration: {e}"))?;
    if let Some(env) = env {
        config
            .set_active_environment(env)
            .map_err(|e| format!("Could not select the environment to sign in to: {e}"))?;
    }
    let env = config
        .get_active_environment()
        .unwrap_or_else(|| "default".to_string());

    let auth = AuthClient::new_with_configuration(
        client_id.to_string(),
        client_secret.to_string(),
        &config,
    );
    let token = auth
        .get_access_token()
        .await
        .map_err(|e| format!("Could not sign in: {e}"))?;

    let mut keyring = Keyring::default();
    keyring
        .put(&env, "client-id".to_string(), client_id.to_string())
        .map_err(|e| format!("Could not store the client id: {e}"))?;
    keyring
        .put(&env, "client-secret".to_string(), client_secret.to_string())
        .map_err(|e| format!("Could not store the client secret: {e}"))?;
    keyring
        .put(&env, "access-token".to_string(), token)
        .map_err(|e| format!("Could not store the access token: {e}"))?;
    Ok(env)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::{ApiCommand, next_command, write_add_environment, write_remove_environment};

    use pcli2::configuration::Configuration;

    use crate::test_support::{PICKER_CONFIG, with_temp_config};

    #[test]
    fn adding_an_environment_writes_it_to_the_configuration() {
        with_temp_config(PICKER_CONFIG, || {
            let result = write_add_environment(
                "gamma",
                "https://gamma-api.example/v3",
                "https://gamma.example",
                "https://gamma.auth.example/token",
            );
            assert!(result.is_ok(), "{result:?}");

            let config = Configuration::load_default().expect("load the configuration");
            assert!(config.has_environment("gamma"));
            let environment = config.get_environment_config("gamma").expect("gamma");
            assert_eq!(environment.api_base_url, "https://gamma-api.example/v3");
            // An add never changes the active selection.
            assert_eq!(config.get_active_environment().as_deref(), Some("beta"));
        });
    }

    #[test]
    fn adding_an_environment_that_exists_is_an_error() {
        with_temp_config(PICKER_CONFIG, || {
            let result = write_add_environment("alpha", "https://x", "https://y", "https://z");
            assert!(result.is_err());
            // The configuration is unchanged.
            let config = Configuration::load_default().expect("load the configuration");
            assert_eq!(config.list_environments(), vec!["alpha", "beta"]);
        });
    }

    #[test]
    fn removing_an_environment_writes_it_out_and_reports_if_it_was_active() {
        with_temp_config(PICKER_CONFIG, || {
            // `beta` is the active environment.
            let was_active = write_remove_environment("beta").expect("remove beta");
            assert!(was_active);

            let config = Configuration::load_default().expect("load the configuration");
            assert!(!config.has_environment("beta"));
            // The active environment and its tenant are cleared with it.
            assert_eq!(config.get_active_environment(), None);
            assert_eq!(config.get_active_tenant_uuid(), None);
            assert_eq!(config.list_environments(), vec!["alpha"]);
        });
    }

    #[test]
    fn removing_an_inactive_environment_keeps_the_active_selection() {
        with_temp_config(PICKER_CONFIG, || {
            // `alpha` is not the active environment.
            let was_active = write_remove_environment("alpha").expect("remove alpha");
            assert!(!was_active);

            let config = Configuration::load_default().expect("load the configuration");
            assert!(!config.has_environment("alpha"));
            // The active environment and its tenant are untouched.
            assert_eq!(config.get_active_environment().as_deref(), Some("beta"));
            assert_eq!(config.list_environments(), vec!["beta"]);
        });
    }

    #[test]
    fn removing_an_environment_that_does_not_exist_is_an_error() {
        with_temp_config(PICKER_CONFIG, || {
            let result = write_remove_environment("nope");
            assert!(result.is_err());
        });
    }

    #[tokio::test]
    async fn queued_listings_collapse_to_the_last_one() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        tx.send(ApiCommand::ListAssets(Some(ids[0]))).unwrap();
        tx.send(ApiCommand::ListAssets(Some(ids[1]))).unwrap();
        tx.send(ApiCommand::RefreshTree).unwrap();
        tx.send(ApiCommand::ListAssets(Some(ids[2]))).unwrap();
        drop(tx);

        let mut pending = None;
        let mut order = Vec::new();
        while let Some(cmd) = next_command(&mut rx, &mut pending).await {
            order.push(match cmd {
                ApiCommand::ListAssets(folder) => folder,
                ApiCommand::RefreshTree => None,
                other => panic!("unexpected {other:?}"),
            });
        }
        // The refresh (`None`) keeps its place between the listings.
        assert_eq!(order, [Some(ids[1]), None, Some(ids[2])]);
    }
}
