use anyhow::{Context, Result, bail};
use confuse::{
    api::Server,
    store::{DEFAULT_PROJECT, Store},
};
use std::{
    env,
    path::{Path, PathBuf},
};

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let command = args.next();
    match command.as_deref() {
        Some("plugin-worker") => return confuse::plugins::worker(),
        Some("plugin") => return confuse::plugins::cli(&args.collect::<Vec<_>>()),
        _ => {}
    }
    let override_root = args.next().map(PathBuf::from);
    let data_dir = data_dir(override_root)?;
    match command.as_deref() {
        Some("desktop") => {
            let home = PathBuf::from(env::var_os("HOME").context("HOME is unavailable")?);
            let store = Store::open(data_dir.join("confuse.sqlite"))?;
            let runtime = tokio::runtime::Runtime::new()?;
            let result = runtime.block_on(confuse::desktop::run(store, home, data_dir));
            runtime.shutdown_timeout(std::time::Duration::from_secs(2));
            result?;
        }
        Some("key") => {
            let store = Store::open(data_dir.join("confuse.sqlite"))?;
            println!(
                "{}",
                serde_json::to_string(&store.create_key(DEFAULT_PROJECT, "sdk")?)?
            );
        }
        Some("serve") => {
            let store = Store::open(data_dir.join("confuse.sqlite"))?;
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(async move {
                let port = env::var("CONFUSE_PORT")
                    .ok()
                    .map(|value| value.parse::<u16>())
                    .transpose()?
                    .unwrap_or(store.endpoint_port()?);
                let server = Server::start(store, port).await?;
                println!("http://{}", server.address);
                tokio::signal::ctrl_c().await?;
                server.stop().await;
                anyhow::Ok(())
            })?;
        }
        _ => bail!(
            "Usage: confuse serve [data-dir] | confuse key [data-dir] | confuse plugin pack <directory> <file.confuse-plugin> | confuse plugin validate <file>"
        ),
    }
    Ok(())
}

fn data_dir(override_root: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(root) = override_root.or_else(|| env::var_os("CONFUSE_DATA_DIR").map(PathBuf::from))
    {
        return Ok(root);
    }
    let home = env::var_os("HOME").context("HOME is unavailable")?;
    Ok(default_data_dir(
        &PathBuf::from(home).join("Library/Application Support"),
    ))
}

fn default_data_dir(app_data: &Path) -> PathBuf {
    let current = app_data.join("io.github.ulinwang.confuse");
    let previous = app_data.join("Confuse-Zero");
    if !current.exists() && previous.exists() {
        return previous;
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_data_dir_reuses_previous_local_data() -> Result<()> {
        let root = tempfile::tempdir()?;
        let current = root.path().join("io.github.ulinwang.confuse");
        let previous = root.path().join("Confuse-Zero");
        std::fs::create_dir(root.path().join("Confuse"))?;
        assert_eq!(default_data_dir(root.path()), current);
        std::fs::create_dir(&previous)?;
        assert_eq!(default_data_dir(root.path()), previous);
        std::fs::create_dir(&current)?;
        assert_eq!(default_data_dir(root.path()), current);
        Ok(())
    }
}
