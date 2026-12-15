//! The daemon as a service of this system: it starts with the user's
//! session, runs in the background and starts again if it stops. One per
//! Habitat home, as the user who installs it (no administrator needed):
//! a systemd user service on Linux, a launchd agent on macOS, and an entry
//! in the user's Run key on Windows.
//!
//! A service does not see the variables of the terminal it was installed
//! from, so the daemon reads the model keys from `env` in Habitat's home
//! (readable only by the user); see [`load_env`].

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Variables `install --with-keys` copies from this terminal to `env`.
pub const KEY_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENROUTER_API_KEY",
    "FIREWORKS_API_KEY",
    "OLLAMA_HOST",
];

/// The service's name, the same everywhere.
const NAME: &str = "habitat";
/// macOS launchd label.
#[cfg(target_os = "macos")]
const LABEL: &str = "ai.habitat.daemon";
/// Windows Run key value.
#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// `env` in Habitat's home: `NAME=value` lines the daemon reads at start.
pub fn env_path(home: &Path) -> PathBuf {
    home.join("env")
}

/// The variables in `env` that this process does not have: the daemon
/// passes them to the runs it starts. Lines are `NAME=value`; `#` starts a
/// comment; quotes around the value are removed.
pub fn load_env(home: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(env_path(home)) else {
        return Vec::new();
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(env_path(home))
            && meta.permissions().mode() & 0o077 != 0
        {
            eprintln!(
                "note: {} can be read by other users; `chmod 600` it.",
                env_path(home).display()
            );
        }
    }
    parse_env(&text)
        .into_iter()
        .filter(|(name, _)| std::env::var_os(name).is_none())
        .collect()
}

fn parse_env(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("export ").unwrap_or(l).split_once('='))
        .map(|(k, v)| {
            let v = v.trim();
            let v = ['"', '\'']
                .iter()
                .find_map(|q| v.strip_prefix(*q).and_then(|v| v.strip_suffix(*q)))
                .unwrap_or(v);
            (k.trim().to_owned(), v.to_owned())
        })
        .filter(|(k, _)| !k.is_empty() && !k.contains(char::is_whitespace))
        .collect()
}

/// Copies the model keys set in this terminal into `env`, keeping what it
/// already holds. Returns the names copied.
pub fn save_keys(home: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let path = env_path(home);
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = existing.lines().map(str::to_owned).collect();
    let mut copied = Vec::new();
    for name in KEY_VARS {
        let Ok(value) = std::env::var(name) else {
            continue;
        };
        lines.retain(|l| {
            l.trim()
                .strip_prefix("export ")
                .unwrap_or(l.trim())
                .split_once('=')
                .is_none_or(|(k, _)| k.trim() != *name)
        });
        lines.push(format!("{name}={value}"));
        copied.push((*name).to_owned());
    }
    if copied.is_empty() {
        return Ok(copied);
    }
    std::fs::create_dir_all(home)?;
    write_private(&path, &(lines.join("\n") + "\n"))?;
    Ok(copied)
}

/// Writes a file only its owner can read, where the system has that.
fn write_private(path: &Path, text: &str) -> Result<(), Box<dyn Error>> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::fs::PermissionsExt;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(text.as_bytes())?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, text)?;
    Ok(())
}

/// This program's path, by the name in PATH when that is the same file
/// (Homebrew's link survives upgrades; the versioned path does not).
pub fn program() -> Result<PathBuf, Box<dyn Error>> {
    let exe = std::env::current_exe()?;
    let real = std::fs::canonicalize(&exe).unwrap_or_else(|_| exe.clone());
    let file = if cfg!(windows) { "habitat.exe" } else { NAME };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(file);
            if std::fs::canonicalize(&candidate).is_ok_and(|c| c == real) {
                return Ok(candidate);
            }
        }
    }
    Ok(exe)
}

/// What `habitat service status` reports.
pub struct Status {
    /// Where the service is registered, if it is.
    pub installed: Option<String>,
}

/// Registers the daemon for `home` and starts it now.
pub fn install(home: &Path) -> Result<String, Box<dyn Error>> {
    let exe = program()?;
    imp::install(home, &exe)
}

/// Stops the daemon and removes the registration.
pub fn uninstall(home: &Path) -> Result<String, Box<dyn Error>> {
    imp::uninstall(home)
}

/// Whether the service is registered.
pub fn status(home: &Path) -> Status {
    imp::status(home)
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = if err.trim().is_empty() {
            String::from_utf8_lossy(&out.stdout).into_owned()
        } else {
            err.into_owned()
        };
        Err(format!("{program} {}: {}", args.join(" "), msg.trim()))
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    fn unit_path() -> Result<PathBuf, Box<dyn Error>> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .ok_or("cannot find your home directory")?;
        Ok(config.join("systemd/user").join(format!("{NAME}.service")))
    }

    pub fn unit(home: &Path, exe: &Path) -> String {
        let path = std::env::var("PATH").unwrap_or_default();
        format!(
            "[Unit]\n\
             Description=Habitat daemon: runs agents on schedule\n\
             After=network-online.target\n\
             \n\
             [Service]\n\
             ExecStart=\"{}\" --home \"{}\" daemon\n\
             Environment=\"PATH={path}\"\n\
             Restart=on-failure\n\
             RestartSec=10\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n",
            exe.display(),
            home.display()
        )
    }

    pub fn install(home: &Path, exe: &Path) -> Result<String, Box<dyn Error>> {
        run("systemctl", &["--user", "show-environment"]).map_err(|e| {
            format!(
                "{e}\nThis system has no systemd for your user (WSL without systemd, a container). \
                 Run `habitat daemon --once` every few minutes from cron instead."
            )
        })?;
        let path = unit_path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, unit(home, exe))?;
        run("systemctl", &["--user", "daemon-reload"])?;
        run(
            "systemctl",
            &["--user", "enable", "--now", &format!("{NAME}.service")],
        )?;
        // Without lingering, user services stop when the user logs out.
        let user = std::env::var("USER").unwrap_or_default();
        let linger = if run("loginctl", &["enable-linger", &user]).is_ok() {
            "It keeps running after you log out.".to_owned()
        } else {
            format!(
                "It stops when you log out; to keep it running: sudo loginctl enable-linger {user}"
            )
        };
        Ok(format!(
            "Installed {} and started it (systemd user service `{NAME}`). {linger}\n\
             Its output: journalctl --user -u {NAME}",
            path.display()
        ))
    }

    pub fn uninstall(_home: &Path) -> Result<String, Box<dyn Error>> {
        let path = unit_path()?;
        let _ = run(
            "systemctl",
            &["--user", "disable", "--now", &format!("{NAME}.service")],
        );
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        let _ = run("systemctl", &["--user", "daemon-reload"]);
        Ok(format!(
            "Stopped the daemon and removed {}.",
            path.display()
        ))
    }

    pub fn status(_home: &Path) -> Status {
        let installed = unit_path()
            .ok()
            .filter(|p| p.exists())
            .map(|p| format!("systemd user service `{NAME}` ({})", p.display()));
        Status { installed }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    fn plist_path() -> Result<PathBuf, Box<dyn Error>> {
        let home = std::env::var_os("HOME").ok_or("cannot find your home directory")?;
        Ok(PathBuf::from(home)
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist")))
    }

    fn xml(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    fn domain() -> Result<String, Box<dyn Error>> {
        Ok(format!("gui/{}", run("id", &["-u"])?.trim()))
    }

    pub fn install(home: &Path, exe: &Path) -> Result<String, Box<dyn Error>> {
        let path = plist_path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let out = home.join("daemon.out");
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
             \t<key>Label</key><string>{LABEL}</string>\n\
             \t<key>ProgramArguments</key><array><string>{}</string><string>--home</string><string>{}</string><string>daemon</string></array>\n\
             \t<key>EnvironmentVariables</key><dict><key>PATH</key><string>{}</string></dict>\n\
             \t<key>RunAtLoad</key><true/>\n\
             \t<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n\
             \t<key>StandardOutPath</key><string>{}</string>\n\
             \t<key>StandardErrorPath</key><string>{}</string>\n\
             </dict>\n</plist>\n",
            xml(&exe.display().to_string()),
            xml(&home.display().to_string()),
            xml(&std::env::var("PATH").unwrap_or_default()),
            xml(&out.display().to_string()),
            xml(&out.display().to_string()),
        );
        std::fs::write(&path, plist)?;
        let domain = domain()?;
        let _ = run("launchctl", &["bootout", &format!("{domain}/{LABEL}")]);
        run(
            "launchctl",
            &["bootstrap", &domain, &path.display().to_string()],
        )?;
        Ok(format!(
            "Installed {} and started it (launchd agent `{LABEL}`). It starts when you log in.",
            path.display()
        ))
    }

    pub fn uninstall(_home: &Path) -> Result<String, Box<dyn Error>> {
        let path = plist_path()?;
        if let Ok(domain) = domain() {
            let _ = run("launchctl", &["bootout", &format!("{domain}/{LABEL}")]);
        }
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        Ok(format!(
            "Stopped the daemon and removed {}.",
            path.display()
        ))
    }

    pub fn status(_home: &Path) -> Status {
        let installed = plist_path()
            .ok()
            .filter(|p| p.exists())
            .map(|p| format!("launchd agent `{LABEL}` ({})", p.display()));
        Status { installed }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;

    fn value(home: &Path, exe: &Path) -> String {
        format!(
            "\"{}\" --home \"{}\" daemon --detach",
            exe.display(),
            home.display()
        )
    }

    pub fn install(home: &Path, exe: &Path) -> Result<String, Box<dyn Error>> {
        run(
            "reg",
            &[
                "add",
                RUN_KEY,
                "/v",
                "Habitat",
                "/t",
                "REG_SZ",
                "/d",
                &value(home, exe),
                "/f",
            ],
        )?;
        // Start it now, as logging in will.
        super::detach(home, exe)?;
        Ok(
            "Installed: the daemon starts when you sign in to Windows (your Run key, entry `Habitat`), \
             with no window. Started it now."
                .to_owned(),
        )
    }

    pub fn uninstall(home: &Path) -> Result<String, Box<dyn Error>> {
        let _ = run("reg", &["delete", RUN_KEY, "/v", "Habitat", "/f"]);
        let stopped = super::stop_running(home);
        Ok(format!(
            "Removed the entry: the daemon no longer starts when you sign in.{}",
            if stopped {
                " Stopped the one running."
            } else {
                ""
            }
        ))
    }

    pub fn status(_home: &Path) -> Status {
        let installed = run("reg", &["query", RUN_KEY, "/v", "Habitat"])
            .ok()
            .map(|_| "starts when you sign in (Run key entry `Habitat`)".to_owned());
        Status { installed }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod imp {
    use super::*;

    pub fn install(_home: &Path, _exe: &Path) -> Result<String, Box<dyn Error>> {
        Err("no service manager on this system yet; run `habitat daemon --once` from cron".into())
    }
    pub fn uninstall(_home: &Path) -> Result<String, Box<dyn Error>> {
        Ok("Nothing installed.".into())
    }
    pub fn status(_home: &Path) -> Status {
        Status { installed: None }
    }
}

/// Starts the daemon for `home` in the background, with no window, and
/// returns at once.
pub fn detach(home: &Path, exe: &Path) -> Result<(), Box<dyn Error>> {
    let mut command = Command::new(exe);
    command
        .arg("--home")
        .arg(home)
        .arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: its runs share a console no one sees.
        // CREATE_NEW_PROCESS_GROUP: Ctrl+C in this terminal does not reach it.
        command.creation_flags(0x0800_0000 | 0x0000_0200);
    }
    command.spawn()?;
    Ok(())
}

/// The daemon lock in `home`: one daemon per home.
pub fn daemon_lock_path(home: &Path) -> PathBuf {
    home.join("daemon.lock")
}

/// Whether a daemon holds the lock for `home` now.
pub fn daemon_running(home: &Path) -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .open(daemon_lock_path(home))
        .is_ok_and(|f| matches!(f.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
}

/// Stops the daemon running for `home`, if its process id is known.
#[cfg(windows)]
fn stop_running(home: &Path) -> bool {
    let Ok(pid) = std::fs::read_to_string(home.join("daemon.pid")) else {
        return false;
    };
    let pid = pid.trim();
    daemon_running(home)
        && Command::new("taskkill")
            .args(["/PID", pid, "/T", "/F"])
            .output()
            .is_ok_and(|o| o.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_read_from_env_without_quotes_or_comments() {
        let parsed = parse_env(
            "# keys\nOPENROUTER_API_KEY=sk-or-1\nexport OPENAI_BASE_URL=\"http://x/v1\"\n\nbad line\nA B=c\n",
        );
        assert_eq!(
            parsed,
            vec![
                ("OPENROUTER_API_KEY".to_owned(), "sk-or-1".to_owned()),
                ("OPENAI_BASE_URL".to_owned(), "http://x/v1".to_owned()),
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_systemd_unit_runs_this_home_with_this_path() {
        let unit = imp::unit(Path::new("/home/a/.habitat"), Path::new("/usr/bin/habitat"));
        assert!(unit.contains("ExecStart=\"/usr/bin/habitat\" --home \"/home/a/.habitat\" daemon"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("Environment=\"PATH="));
    }
}
