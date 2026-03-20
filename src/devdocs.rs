use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

const DEVDOCS_API: &str = "https://devdocs.io/docs/docs.json";
const DEVDOCS_CDN: &str = "https://documents.devdocs.io";

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DocMeta {
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub release: Option<String>,
    #[serde(rename = "type", default)]
    pub doc_type: Option<String>,
    #[serde(default)]
    pub mtime: Option<u64>,
    #[serde(default)]
    pub db_size: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct DocIndex {
    pub entries: Vec<IndexEntry>,
}

#[derive(Debug, Deserialize)]
pub struct IndexEntry {
    pub name: String,
    pub path: String,
    #[serde(rename = "type", default)]
    pub entry_type: Option<String>,
}

/// Fetch list of all available docs, with local cache fallback
pub async fn fetch_all_docs(
    client: &reqwest::Client,
    data_dir: &std::path::Path,
) -> Result<Vec<DocMeta>> {
    let cache_path = data_dir.join("docs_list.json");

    // Try fetching from network
    match client.get(DEVDOCS_API).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(bytes) = resp.bytes().await {
                // Save to cache
                let _ = tokio::fs::write(&cache_path, &bytes).await;
                if let Ok(docs) = serde_json::from_slice::<Vec<DocMeta>>(&bytes) {
                    return Ok(docs);
                }
            }
        }
        _ => {
            tracing::info!("Network unavailable, using cached docs list");
        }
    }

    // Fallback to local cache
    if cache_path.exists() {
        let data = tokio::fs::read(&cache_path).await?;
        let docs: Vec<DocMeta> = serde_json::from_slice(&data)?;
        return Ok(docs);
    }

    anyhow::bail!("No docs list available (offline and no cache)")
}

/// Install a documentation set: download index + db.json content
pub async fn install_doc(
    client: &reqwest::Client,
    db: &Arc<Mutex<Connection>>,
    data_dir: &std::path::Path,
    slug: &str,
) -> Result<()> {
    // 1. Fetch the docs list to get metadata
    let all_docs = fetch_all_docs(client, data_dir).await?;
    let meta = all_docs
        .iter()
        .find(|d| d.slug == slug)
        .ok_or_else(|| anyhow::anyhow!("Doc '{}' not found", slug))?;

    // 2. Fetch the index
    let index_url = format!("{}/{}/index.json", DEVDOCS_CDN, slug);
    tracing::info!("Fetching index: {}", index_url);
    let index: DocIndex = client.get(&index_url).send().await?.json().await?;

    // 3. Fetch db.json (all content in one file)
    let db_url = format!("{}/{}/db.json", DEVDOCS_CDN, slug);
    tracing::info!("Fetching content: {}", db_url);
    let db_content: HashMap<String, String> = client.get(&db_url).send().await?.json().await?;

    // 4. Save db.json to local disk
    let doc_dir = data_dir.join("docs").join(slug);
    tokio::fs::create_dir_all(&doc_dir).await?;
    let db_path = doc_dir.join("db.json");
    let json_bytes = serde_json::to_vec(&db_content)?;
    tokio::fs::write(&db_path, &json_bytes).await?;

    // 5. Store entries in SQLite
    let entries: Vec<(String, String, String)> = index
        .entries
        .iter()
        .map(|e| {
            (
                e.name.clone(),
                e.path.clone(),
                e.entry_type.clone().unwrap_or_default(),
            )
        })
        .collect();

    let db = db.lock().await;
    crate::db::insert_doc(&db, slug, &meta.name, meta.version.as_deref())?;
    crate::db::insert_entries(&db, slug, &entries)?;

    tracing::info!(
        "Installed {} ({} entries, {} content pages)",
        slug,
        index.entries.len(),
        db_content.len(),
    );

    Ok(())
}
