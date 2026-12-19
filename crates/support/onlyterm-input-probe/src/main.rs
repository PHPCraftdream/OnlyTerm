//! `onlyterm-input-probe`: a test stand, not part of the product.
//!
//! ```text
//! onlyterm-input-probe drive --out <report.json> [--mode codex-framed|native]... [--fixture <id>]...
//! onlyterm-input-probe receive          (started by `drive`, not by hand)
//! ```
//!
//! `drive` loads the `conpty.dll` / `OpenConsole.exe` pair that lies beside
//! this executable, so each pair is tested by a fresh copy of the executable
//! in its own folder. See `docs/plans/2026-12-17-conpty-paste-dev-api.md`.

mod decode;
#[cfg(windows)]
mod driver;
mod fixtures;
#[cfg(windows)]
mod receiver;
mod report;

#[cfg(windows)]
fn main() {
    std::process::exit(match real_main() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("onlyterm-input-probe: {err:#}");
            3
        }
    });
}

#[cfg(windows)]
fn real_main() -> anyhow::Result<i32> {
    use report::Mode;
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("receive") => {
            let dir = std::env::var("ONLYTERM_PROBE_DIR")?;
            let mode = std::env::var("ONLYTERM_PROBE_MODE")?;
            let mode = Mode::parse(&mode).ok_or_else(|| anyhow::anyhow!("unknown mode {mode}"))?;
            receiver::run(std::path::Path::new(&dir), mode)?;
            Ok(0)
        }
        Some("drive") => {
            let mut out = None;
            let mut modes = Vec::new();
            let mut ids = Vec::new();
            while let Some(flag) = args.next() {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))?;
                match flag.as_str() {
                    "--out" => out = Some(std::path::PathBuf::from(value)),
                    "--mode" => modes.push(
                        Mode::parse(&value)
                            .ok_or_else(|| anyhow::anyhow!("unknown mode {value}"))?,
                    ),
                    "--fixture" => ids.push(value),
                    _ => anyhow::bail!("unknown option {flag}"),
                }
            }
            let out = out.ok_or_else(|| anyhow::anyhow!("--out is required"))?;
            if modes.is_empty() {
                modes = vec![Mode::CodexFramed, Mode::Native];
            }
            let selected: Vec<&'static fixtures::Fixture> = if ids.is_empty() {
                fixtures::FIXTURES.iter().collect()
            } else {
                ids.iter()
                    .map(|id| {
                        fixtures::find(id).ok_or_else(|| anyhow::anyhow!("unknown fixture {id}"))
                    })
                    .collect::<anyhow::Result<_>>()?
            };
            let cases: Vec<_> = modes
                .iter()
                .flat_map(|mode| selected.iter().map(move |fixture| (*mode, *fixture)))
                .collect();
            driver::run(&out, &cases)
        }
        Some("drive-app") => {
            let mut exe = None;
            let mut app_args = Vec::new();
            let mut envs = Vec::new();
            let mut cwd = None;
            let mut fixture = None;
            let mut ready = None;
            let mut out = None;
            let mut ready_s = 60;
            let mut settle_ms = 2000;
            let mut size = (120u16, 40u16);
            while let Some(flag) = args.next() {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))?;
                match flag.as_str() {
                    "--exe" => exe = Some(std::path::PathBuf::from(value)),
                    "--arg" => app_args.push(value),
                    "--env" => {
                        let (key, val) = value
                            .split_once('=')
                            .ok_or_else(|| anyhow::anyhow!("--env needs KEY=VALUE"))?;
                        envs.push((key.to_string(), val.to_string()));
                    }
                    "--cwd" => cwd = Some(std::path::PathBuf::from(value)),
                    "--fixture" => {
                        fixture = Some(
                            fixtures::find(&value)
                                .ok_or_else(|| anyhow::anyhow!("unknown fixture {value}"))?,
                        )
                    }
                    "--ready" => ready = Some(value),
                    "--out" => out = Some(std::path::PathBuf::from(value)),
                    "--ready-timeout-s" => ready_s = value.parse()?,
                    "--settle-ms" => settle_ms = value.parse()?,
                    "--size" => {
                        let (c, r) = value
                            .split_once('x')
                            .ok_or_else(|| anyhow::anyhow!("--size needs COLSxROWS"))?;
                        size = (c.parse()?, r.parse()?);
                    }
                    _ => anyhow::bail!("unknown option {flag}"),
                }
            }
            let need = |what: &str| anyhow::anyhow!("{what} is required");
            driver::run_app(&driver::AppOptions {
                exe: exe.ok_or_else(|| need("--exe"))?,
                args: app_args,
                envs,
                cwd: cwd.ok_or_else(|| need("--cwd"))?,
                fixture: fixture.ok_or_else(|| need("--fixture"))?,
                ready: ready.ok_or_else(|| need("--ready"))?,
                ready_timeout: std::time::Duration::from_secs(ready_s),
                settle: std::time::Duration::from_millis(settle_ms),
                size,
                out: out.ok_or_else(|| need("--out"))?,
            })
        }
        _ => {
            eprintln!(
                "usage: onlyterm-input-probe drive --out <report.json> [--mode M]... [--fixture ID]...\n       onlyterm-input-probe drive-app --exe <app> --cwd <dir> --fixture <id> --ready <screen text> --out <report.json> [--arg A]... [--env K=V]..."
            );
            Ok(3)
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("onlyterm-input-probe needs Windows (ConPTY)");
    std::process::exit(3);
}
