use super::*;
use serde::Deserialize;
use std::io::Write;
use std::sync::Arc;
use tempfile::NamedTempFile;
use tokio::sync::Semaphore;

async fn fetch_base16_list() -> anyhow::Result<Vec<String>> {
    let data = fetch_url_as_str(
        "https://raw.githubusercontent.com/chriskempson/base16-schemes-source/main/list.yaml",
    )
    .await?;

    let mapping: HashMap<String, String> = serde_saphyr::from_str(&data)?;
    Ok(mapping.into_values().collect())
}

async fn fetch_repo_tarball(repo_url: &str, branch: &str) -> anyhow::Result<Vec<u8>> {
    let tarball_url = format!("{repo_url}/tarball/{branch}");
    fetch_url(&tarball_url).await
}

#[derive(Deserialize, Debug)]
#[allow(non_snake_case, dead_code)]
struct Base16Scheme {
    pub scheme: String,
    pub author: String,
    pub base00: String,
    pub base01: String,
    pub base02: String,
    pub base03: String,
    pub base04: String,
    pub base05: String,
    pub base06: String,
    pub base07: String,
    pub base08: String,
    pub base09: String,
    pub base0A: String,
    pub base0B: String,
    pub base0C: String,
    pub base0D: String,
    pub base0E: String,
    pub base0F: String,
}

/// The schemes in the yaml files of a gzipped tarball. A file that is not a
/// scheme is skipped; a tarball that cannot be read is an error.
fn extract_scheme_yamls(url: &str, tar_data: &[u8]) -> anyhow::Result<Vec<Scheme>> {
    let mut schemes = vec![];

    limits::for_each_file(tar_data, &["yaml", "yml"], |_path, data| {
        let mut dest_file = NamedTempFile::new()?;
        dest_file.write_all(&data)?;
        dest_file.flush()?;

        if let Ok(mut scheme) =
            onlyterm_color_funcs::schemes::base16::Base16Scheme::load_file(dest_file.path())
        {
            let Some(name) = scheme.metadata.name.clone() else {
                return Ok(());
            };
            let name = format!("{name} (base16)");
            scheme.metadata.name = Some(name.clone());
            scheme.metadata.origin_url = Some(url.to_string());
            apply_nightly_version(&mut scheme.metadata);

            schemes.push(Scheme {
                name,
                file_name: None,
                data: scheme,
            });
        }
        Ok(())
    })?;

    Ok(schemes)
}

/// The unpacking is blocking work: off the threads of the runtime.
async fn extract_off_runtime(url: &str, tar_data: Vec<u8>) -> anyhow::Result<Vec<Scheme>> {
    let url = url.to_string();
    tokio::task::spawn_blocking(move || extract_scheme_yamls(&url, &tar_data)).await?
}

async fn sync_repo(repo: &str) -> anyhow::Result<Vec<Scheme>> {
    let topic = CACHE
        .topic("default-branch")
        .context("creating main branch topic")?;

    if let Ok(Some(hit)) = topic.get(repo) {
        let branch = String::from_utf8_lossy(&hit.data).to_string();
        let tb = fetch_repo_tarball(repo, &branch).await?;
        return extract_off_runtime(repo, tb).await;
    }

    for branch in ["main", "master"] {
        if let Ok(tb) = fetch_repo_tarball(repo, branch).await {
            topic.set(repo, branch.as_bytes(), Duration::from_secs(86400))?;
            return extract_off_runtime(repo, tb).await;
        }
    }
    anyhow::bail!("couldn't figure out branch for {repo}");
}

pub async fn sync() -> anyhow::Result<Vec<Scheme>> {
    let repos = fetch_base16_list().await?;
    let mut tasks = vec![];
    let semaphore = Arc::new(Semaphore::new(10));
    for repo in repos {
        let permit = semaphore.clone().acquire_owned().await.unwrap();
        let task_repo = repo.clone();
        tasks.push((
            repo,
            tokio::spawn(async move {
                let _permit = permit;
                sync_repo(&task_repo).await
            }),
        ));
    }

    // A source that fails is told, with the others, before anything is written.
    let mut schemes = vec![];
    let mut failures = limits::Failures::default();
    for (repo, task) in tasks {
        match task.await {
            Ok(Ok(mut items)) => schemes.append(&mut items),
            Ok(Err(err)) => failures.push(repo, err),
            Err(err) => failures.push(repo, err.into()),
        }
    }
    failures.finish("sync base16", limits::allow_partial())?;

    Ok(schemes)
}
