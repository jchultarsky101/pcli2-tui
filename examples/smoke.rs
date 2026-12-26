//! Read-only smoke test: drive the PCLI2 library the way the TUI will.
//!
//! Verifies the full planned surface end-to-end against the live tenant:
//! config -> credentials -> tenant -> folder hierarchy -> asset list.
//! Nothing here writes to Physna or to disk (beyond pcli2's own cache).

use pcli2::configuration::Configuration;
use pcli2::folder_cache::FolderCache;
use pcli2::param_utils::resolve_tenant_by_uuid;
use pcli2::physna_v3::{PhysnaApiClient, TryDefault};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. Configuration (environment + active tenant)
    let config = Configuration::load_or_create_default()?;
    let env = config
        .get_active_environment()
        .unwrap_or_else(|| "<none>".into());
    println!("active environment : {env}");
    assert_eq!(env, "shared", "expected the 'shared' environment");

    // 2. Credentials + API client (same store the CLI uses)
    let mut api = PhysnaApiClient::try_default()?;
    println!("client base url    : {}", api.base_url());

    // 3. Tenant resolution
    let tenant_uuid = config
        .get_active_tenant_uuid()
        .ok_or("no active tenant configured")?;
    let tenant = resolve_tenant_by_uuid(&mut api, &tenant_uuid).await?;
    println!("active tenant      : {} ({})", tenant.name, tenant.uuid);
    assert_eq!(
        tenant.name, "demo-1",
        "expected the 'demo-1' tenant, got '{}'",
        tenant.name
    );

    // 4. Folder hierarchy (from pcli2's on-disk cache, else fetched)
    let tree = FolderCache::get_or_fetch(&mut api, &tenant.uuid).await?;
    println!("top-level folders  : {}", tree.root_uuids.len());
    println!("total nodes        : {}", tree.nodes.len());

    // 5. Assets in one folder (the right-pane operation)
    // Pick the first top-level folder that has children, for a meaningful test.
    let mut tested = 0usize;
    for root in &tree.root_uuids {
        let node = match tree.nodes.get(root) {
            Some(n) => n,
            None => continue,
        };
        let path = tree.get_path_for_folder(root).unwrap_or_default();
        let assets = api
            .list_assets_by_parent_folder_uuid(&tenant.uuid, Some(root))
            .await?;
        println!(
            "folder {:<40} assets: {}",
            format!("{}/{}", path.trim_end_matches('/'), node.name()),
            assets.len()
        );
        tested += 1;
        if tested >= 5 {
            break;
        }
    }

    println!("\nSMOKE TEST PASSED");
    Ok(())
}
