//! `habitat-guest`: the small program that runs inside a Habitat VM.
//!
//! It is started by the VM's init, talks to the host over a virtio-serial
//! port (`/dev/virtio-ports/habitat.control` by default) with the protocol in
//! `habitat_bodies::protocol`, runs commands in `/workspace` and mirrors that
//! folder to and from the host. It never reaches the network: the VM has no
//! network card unless the host gives it one.
//!
//! Usage: `habitat-guest [PORT|-] [WORKSPACE]`. `-` uses standard input and
//! output, for tests.

use habitat_bodies::protocol::{self, Op, READY, Request, Response};
use habitat_bodies::{Body, Exec, HostBody};
use std::fs::OpenOptions;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let port = args
        .next()
        .unwrap_or_else(|| "/dev/virtio-ports/habitat.control".into());
    let workspace = PathBuf::from(args.next().unwrap_or_else(|| "/workspace".into()));
    let result = if port == "-" {
        serve(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
            &workspace,
        )
    } else {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&port)
            .and_then(|file| {
                let reader = file.try_clone()?;
                serve(reader, file, &workspace)
            })
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("habitat-guest: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Answers requests until `shutdown` or the end of the stream.
fn serve(input: impl Read, mut output: impl Write, workspace: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(workspace)?;
    let mut body = HostBody::new(workspace);
    body.start().map_err(std::io::Error::other)?;
    output.write_all(format!("\n{READY}\n").as_bytes())?;
    output.flush()?;
    let mut input = BufReader::new(input);
    while let Some(request) = protocol::receive::<Request>(&mut input)? {
        let stop = request.op == Op::Shutdown;
        let response = handle(&body, workspace, request);
        protocol::send(&mut output, &response)?;
        if stop {
            break;
        }
    }
    Ok(())
}

/// Starts Lightpanda as a CDP server on the loopback and waits until it
/// accepts connections.
fn start_browser(port: u16, proxy: Option<&str>) -> std::io::Result<()> {
    let program = "/usr/local/bin/lightpanda";
    if !Path::new(program).exists() {
        return Err(std::io::Error::other(
            "this VM image has no browser; use the full image (image-v0.2.0 or later)",
        ));
    }
    let addr = format!("127.0.0.1:{port}");
    if std::net::TcpStream::connect(&addr).is_ok() {
        return Ok(());
    }
    let mut command = std::process::Command::new(program);
    command.args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()]);
    if let Some(proxy) = proxy {
        command.args(["--http-proxy", proxy]);
    }
    command
        .env("LIGHTPANDA_DISABLE_TELEMETRY", "true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create("/tmp/lightpanda.log")?)
        .spawn()?;
    for _ in 0..100 {
        if std::net::TcpStream::connect(&addr).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(std::io::Error::other(format!(
        "the browser did not start: {}",
        std::fs::read_to_string("/tmp/lightpanda.log")
            .unwrap_or_default()
            .trim()
    )))
}

/// Opens the serial port in raw mode and serves the proxy tunnel on it.
/// Sets the system clock with `date`, which every image has.
fn set_clock(unix_seconds: u64) -> std::io::Result<()> {
    let status = std::process::Command::new("date")
        .args(["-u", "-s", &format!("@{unix_seconds}")])
        .stdout(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("date exited with {status}")))
    }
}

fn start_network(port: &str, listen: &str) -> std::io::Result<()> {
    // A serial line echoes and edits what passes through it; a virtio port
    // carries bytes as they are.
    if port.starts_with("/dev/tty") {
        let status = std::process::Command::new("stty")
            .args(["-F", port, "raw", "-echo"])
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other(format!("stty failed on {port}")));
        }
    }
    let serial = OpenOptions::new().read(true).write(true).open(port)?;
    let serial_in = serial.try_clone()?;
    // Bound before answering, so the first command can use the proxy.
    let listener = std::net::TcpListener::bind(listen)?;
    std::thread::spawn(move || {
        if let Err(e) = habitat_bodies::netmux::serve_guest(serial_in, serial, listener) {
            eprintln!("habitat-guest: network tunnel stopped: {e}");
        }
    });
    Ok(())
}

fn handle(body: &HostBody, workspace: &Path, request: Request) -> Response {
    let id = request.id;
    let fail = |error: String| Response {
        id,
        ok: false,
        error: Some(error),
        ..Response::default()
    };
    match request.op {
        Op::Ping => Response {
            id,
            ok: true,
            protocol: Some(protocol::PROTOCOL),
            ..Response::default()
        },
        Op::Shutdown => Response {
            id,
            ok: true,
            ..Response::default()
        },
        Op::SetClock { unix_seconds } => match set_clock(unix_seconds) {
            Ok(()) => Response {
                id,
                ok: true,
                ..Response::default()
            },
            Err(e) => fail(format!("cannot set the clock: {e}")),
        },
        Op::Exec {
            program,
            args,
            dir,
            env,
            stdin,
            timeout_ms,
        } => {
            let stdin = match stdin.map(|s| protocol::decode(&s)).transpose() {
                Ok(stdin) => stdin,
                Err(e) => return fail(e),
            };
            // Home is the workspace: what the agent keeps there comes back to
            // the host, and `~` is where agents tend to put things.
            let mut env = env;
            if !env.iter().any(|(k, _)| k == "HOME") {
                env.insert(0, ("HOME".into(), workspace.display().to_string()));
            }
            let exec = Exec {
                program,
                args,
                dir: dir.map(PathBuf::from),
                env,
                stdin,
                timeout: Duration::from_millis(timeout_ms),
            };
            match body.exec(&exec) {
                Ok(out) => Response {
                    id,
                    ok: true,
                    code: out.code,
                    stdout: Some(protocol::encode(&out.stdout)),
                    stderr: Some(protocol::encode(&out.stderr)),
                    timed_out: out.timed_out,
                    truncated: out.truncated,
                    ..Response::default()
                },
                Err(e) => fail(e.to_string()),
            }
        }
        Op::Put { tar } => match protocol::decode(&tar)
            .and_then(|bytes| protocol::mirror(&bytes, workspace).map_err(|e| e.to_string()))
        {
            Ok(()) => Response {
                id,
                ok: true,
                ..Response::default()
            },
            Err(e) => fail(e),
        },
        Op::Network { port, listen } => match start_network(&port, &listen) {
            Ok(()) => Response {
                id,
                ok: true,
                ..Response::default()
            },
            Err(e) => fail(format!("cannot start the network tunnel: {e}")),
        },
        Op::Browser { port, proxy } => match start_browser(port, proxy.as_deref()) {
            Ok(()) => Response {
                id,
                ok: true,
                ..Response::default()
            },
            Err(e) => fail(format!("cannot start the browser: {e}")),
        },
        Op::Get => match protocol::pack(workspace) {
            Ok(bytes) => Response {
                id,
                ok: true,
                tar: Some(protocol::encode(&bytes)),
                ..Response::default()
            },
            Err(e) => fail(e.to_string()),
        },
    }
}
