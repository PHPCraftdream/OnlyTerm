use super::*;
use std::io::Write;
use tempfile::NamedTempFile;

fn load_sexy_file<P: AsRef<Path> + std::fmt::Debug>(path: P) -> anyhow::Result<Scheme> {
    let mut scheme = onlyterm_color_funcs::schemes::sexy::Sexy::load_file(&path)?;
    let name = format!("{} (terminal.sexy)", scheme.metadata.name.unwrap());
    scheme.metadata.name = Some(name.clone());
    scheme
        .metadata
        .origin_url
        .replace("https://github.com/stayradiated/terminal.sexy".to_string());
    apply_nightly_version(&mut scheme.metadata);

    Ok(Scheme {
        name,
        file_name: None,
        data: scheme,
    })
}

pub async fn sync_sexy() -> anyhow::Result<Vec<Scheme>> {
    let tar_data =
        fetch_url("https://github.com/stayradiated/terminal.sexy/tarball/master").await?;

    // The unpacking is blocking work: off the threads of the runtime.
    tokio::task::spawn_blocking(move || {
        let mut schemes = vec![];
        limits::for_each_file(&tar_data, &["json"], |_path, data| {
            let mut dest_file = NamedTempFile::new()?;
            dest_file.write_all(&data)?;
            dest_file.flush()?;

            if let Ok(scheme) = load_sexy_file(dest_file.path()) {
                schemes.push(scheme);
            }
            Ok(())
        })?;
        anyhow::Ok(schemes)
    })
    .await?
}
