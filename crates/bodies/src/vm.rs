//! The VM body: the agent runs in its own microVM, started with QEMU.
//!
//! The VM boots a small Linux image, has **no network card**, and sees only
//! a mirror of the agent's workspace. The image is a kernel, a tiny boot
//! initramfs and the system (Ubuntu) as a read-only disk: the boot step lays
//! a writable layer in memory over the disk and switches to it, so the system
//! is read from disk as needed instead of being unpacked into memory.
//! `habitat-guest` comes from this build of Habitat when it can be found
//! ([`find_guest`]), added to the boot initramfs; otherwise the image's own
//! is used. The host talks to `habitat-guest` over a virtio-serial port
//! (`habitat.control`) connected to a local TCP socket, and tunnels the
//! VM's network over a second one (`habitat.net`); the serial port is the
//! kernel console, written to a log file. virtio-serial works the same on
//! x86-64 and ARM64, whose `virt` machine has a single serial port.
//!
//! Before each command the host workspace is copied in; after it, the guest
//! workspace is copied back, so file tools on the host and commands in the VM
//! see the same files. Only changed files are written, keeping their time
//! (see [`protocol::mirror`]). The VM is thrown away on `stop`.
//!
//! The accelerator is the platform's hypervisor: WHPX on Windows, KVM on
//! Linux, HVF on macOS. TCG (software emulation) works anywhere, slowly, and
//! is only used when asked for or when nothing else is available on Linux.

use crate::protocol::{self, Op, READY, Request, Response};
use crate::{Body, BodyError, BodyKind, Capabilities, Exec, ExecOutput, Isolation};
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The hypervisor QEMU uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accel {
    /// Windows Hypervisor Platform.
    Whpx,
    /// Linux KVM.
    Kvm,
    /// macOS Hypervisor.framework.
    Hvf,
    /// Software emulation: works anywhere, many times slower.
    Tcg,
}

impl Accel {
    /// The value for `-accel`.
    pub fn name(self) -> &'static str {
        match self {
            Accel::Whpx => "whpx",
            Accel::Kvm => "kvm",
            Accel::Hvf => "hvf",
            Accel::Tcg => "tcg",
        }
    }

    /// The platform's hypervisor; on Linux without usable KVM, TCG.
    pub fn for_this_machine() -> Self {
        if cfg!(windows) {
            Accel::Whpx
        } else if cfg!(target_os = "macos") {
            Accel::Hvf
        } else if std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/kvm")
            .is_ok()
        {
            Accel::Kvm
        } else {
            Accel::Tcg
        }
    }
}

/// Whether VMs run on this processor: x86-64 and ARM64. The VM has the
/// host's architecture, so the hypervisor runs it natively.
pub const ARCH_SUPPORTED: bool = cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));

/// A VM's processor architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    /// x86-64: QEMU's default PC machine.
    X86_64,
    /// ARM64: QEMU's `virt` machine.
    Aarch64,
}

impl Arch {
    /// This machine's.
    pub fn for_this_machine() -> Self {
        if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else {
            Arch::X86_64
        }
    }

    /// The name used for images and targets: `x86_64` or `aarch64`.
    pub fn name(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
        }
    }

    /// The QEMU program that emulates it.
    pub fn qemu(self) -> String {
        format!(
            "qemu-system-{}{}",
            self.name(),
            std::env::consts::EXE_SUFFIX
        )
    }

    /// The kernel's name for the serial console.
    fn console(self) -> &'static str {
        match self {
            Arch::X86_64 => "ttyS0",
            Arch::Aarch64 => "ttyAMA0",
        }
    }

    /// Machine and CPU arguments for this accelerator.
    fn machine(self, accel: Accel) -> Vec<String> {
        match self {
            Arch::X86_64 => vec![],
            Arch::Aarch64 => vec![
                "-machine".into(),
                "virt".into(),
                "-cpu".into(),
                // A hypervisor passes the host's CPU through; emulation
                // offers every feature it knows.
                if accel == Accel::Tcg { "max" } else { "host" }.into(),
            ],
        }
    }
}

/// The Rust target the guest is built for on this processor, such as
/// `x86_64-unknown-linux-musl`.
pub fn guest_target() -> String {
    format!("{}-unknown-linux-musl", Arch::for_this_machine().name())
}

/// The `habitat-guest` built with this Habitat, to put in VMs so the two
/// always match: `HABITAT_GUEST` if set; else `habitat-guest` next to this
/// program or in `../lib/habitat` from it (where installers put it); else,
/// in a source checkout, the newest [`guest_target`] build in its `target`
/// folder. Only Linux
/// programs are taken. `None` means the image's own guest is used.
pub fn find_guest() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("HABITAT_GUEST") {
        let path = PathBuf::from(path);
        return is_linux_program(&path).then_some(path);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let installed = [
        dir.join("habitat-guest"),
        dir.join("../lib/habitat/habitat-guest"),
    ];
    if let Some(found) = installed.into_iter().find(|p| is_linux_program(p)) {
        return Some(found);
    }
    dir.ancestors()
        .take(4)
        .flat_map(|a| {
            ["release", "debug"].map(|p| a.join(guest_target()).join(p).join("habitat-guest"))
        })
        .filter(|p| is_linux_program(p))
        .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

fn is_linux_program(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"\x7fELF"
}

/// The boot initramfs with `guest` added as `/habitat-guest`: the kernel
/// unpacks concatenated archives in order, so a second, uncompressed one is
/// appended after the first.
pub fn with_guest(boot: &[u8], guest: &[u8]) -> Vec<u8> {
    fn entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
        let header = format!(
            "070701{:08X}{mode:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}{:08X}",
            1,
            0,
            0,
            1,
            0,
            data.len(),
            0,
            0,
            0,
            0,
            name.len() + 1,
            0
        );
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        pad4(out);
        out.extend_from_slice(data);
        pad4(out);
    }
    fn pad4(out: &mut Vec<u8>) {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    let mut out = boot.to_vec();
    pad4(&mut out);
    entry(&mut out, "habitat-guest", 0o100755, guest);
    entry(&mut out, "TRAILER!!!", 0, &[]);
    out
}

/// How to start the VM.
#[derive(Debug, Clone)]
pub struct VmConfig {
    /// `qemu-system-x86_64` or `qemu-system-aarch64`.
    pub qemu: PathBuf,
    /// The VM's architecture: the host's.
    pub arch: Arch,
    /// Linux kernel.
    pub kernel: PathBuf,
    /// Boot initramfs: busybox and the step that mounts the system disk.
    pub initrd: PathBuf,
    /// The system as a read-only disk.
    pub rootfs: PathBuf,
    /// A `habitat-guest` to use instead of the image's own.
    pub guest: Option<PathBuf>,
    /// Hypervisor.
    pub accel: Accel,
    /// Memory in MiB.
    pub memory_mib: u32,
    /// Virtual CPUs.
    pub cpus: u32,
    /// How long booting may take.
    pub boot_timeout: Duration,
    /// Where the kernel console and QEMU's own messages are written.
    pub log_dir: PathBuf,
    /// The broker's proxy port. With it, programs in the VM reach the
    /// network through a tunnel to that proxy; without it, not at all.
    pub network: Option<u16>,
    /// An empty disk of this many MiB, the VM's `/dev/vdb`, for what does
    /// not fit in memory (Docker's images and containers). The file grows
    /// as it is written, lives next to the logs and is deleted when the VM
    /// stops.
    pub scratch_mib: Option<u64>,
}

impl VmConfig {
    /// The image in `images` (`vmlinuz`, `boot.cpio.gz`, `rootfs.img`), the
    /// guest from [`find_guest`], and QEMU from `PATH` or its usual install
    /// folder.
    pub fn find(images: &Path, log_dir: &Path) -> Result<Self, BodyError> {
        let kernel = images.join("vmlinuz");
        let initrd = images.join("boot.cpio.gz");
        let rootfs = images.join("rootfs.img");
        if !rootfs.exists() && images.join("initramfs.cpio.gz").exists() {
            return Err(BodyError::Unavailable(format!(
                "the VM image in {} is older than this Habitat: delete that folder and the \
                 current one is downloaded on the next run",
                images.display()
            )));
        }
        for file in [&kernel, &initrd, &rootfs] {
            if !file.exists() {
                return Err(BodyError::Unavailable(format!(
                    "VM image missing: {} (build it with images/build.sh)",
                    file.display()
                )));
            }
        }
        let arch = Arch::for_this_machine();
        let qemu = find_qemu(arch).ok_or_else(|| {
            BodyError::Unavailable(format!(
                "{} not found: `habitat setup` installs QEMU",
                arch.qemu()
            ))
        })?;
        Ok(Self {
            qemu,
            arch,
            kernel,
            initrd,
            rootfs,
            guest: find_guest(),
            accel: Accel::for_this_machine(),
            memory_mib: DEFAULT_MEMORY_MIB,
            cpus: 2,
            boot_timeout: Duration::from_secs(120),
            log_dir: log_dir.to_owned(),
            network: None,
            scratch_mib: None,
        })
    }
}

/// Finds QEMU for `arch` in `PATH` or `C:\Program Files\qemu`.
pub fn find_qemu(arch: Arch) -> Option<PathBuf> {
    let name = arch.qemu();
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if cfg!(windows) {
        dirs.push(PathBuf::from(r"C:\Program Files\qemu"));
    }
    dirs.into_iter().map(|d| d.join(&name)).find(|p| p.exists())
}

/// QEMU, stopped when this is dropped: a boot that fails halfway, or a VM
/// that is dropped, never leaves it running.
struct Qemu(Child);

impl std::ops::Deref for Qemu {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for Qemu {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Qemu {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct Running {
    child: Qemu,
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    mux: Option<crate::netmux::HostMux>,
}

/// Runs the agent in its own VM.
pub struct VmBody {
    config: VmConfig,
    workspace: PathBuf,
    running: Mutex<Option<Running>>,
    next_id: AtomicU64,
}

impl VmBody {
    /// A VM body mirroring `workspace`.
    pub fn new(config: VmConfig, workspace: impl Into<PathBuf>) -> Self {
        Self {
            config,
            workspace: workspace.into(),
            running: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    /// The scratch disk's file, when [`VmConfig::scratch_mib`] asks for one.
    fn scratch(&self) -> PathBuf {
        self.config.log_dir.join("vm-scratch.img")
    }

    /// Deletes the scratch disk, if there is one.
    fn remove_scratch(&self) {
        if self.config.scratch_mib.is_some() {
            let _ = std::fs::remove_file(self.scratch());
        }
    }

    /// The initramfs QEMU boots: the image's, or one with the guest added,
    /// written next to the logs by [`VmBody::boot`].
    fn initrd(&self) -> PathBuf {
        match &self.config.guest {
            Some(_) => self.config.log_dir.join("vm-boot.cpio"),
            None => self.config.initrd.clone(),
        }
    }

    /// The QEMU arguments for a control socket on `port`, and a network
    /// tunnel socket on `net` when the VM has network.
    pub fn qemu_args(&self, port: u16, net: Option<u16>) -> Vec<String> {
        let c = &self.config;
        let console = c.log_dir.join("vm-console.log");
        let port_for = |id: &str, tcp: u16| {
            [
                "-chardev".to_owned(),
                format!("socket,id={id},host=127.0.0.1,port={tcp}"),
                "-device".to_owned(),
                format!("virtserialport,bus=vs.0,chardev={id},name=habitat.{id}"),
            ]
        };
        c.arch
            .machine(c.accel)
            .into_iter()
            .chain([
                "-nodefaults".into(),
                "-no-user-config".into(),
                "-display".into(),
                "none".into(),
                "-no-reboot".into(),
                "-accel".into(),
                c.accel.name().into(),
                "-m".into(),
                c.memory_mib.to_string(),
                "-smp".into(),
                c.cpus.to_string(),
                "-kernel".into(),
                c.kernel.display().to_string(),
                "-initrd".into(),
                self.initrd().display().to_string(),
                "-append".into(),
                format!("console={} quiet panic=-1", c.arch.console()),
                // No network card: the agent reaches nothing unless the broker
                // gives it a way out.
                "-nic".into(),
                "none".into(),
                "-chardev".into(),
                format!("file,id=console,path={}", console.display()),
                "-serial".into(),
                "chardev:console".into(),
                // The system disk, read-only: every VM shares the same file.
                "-drive".into(),
                format!(
                    "file={},if=virtio,format=raw,readonly=on",
                    c.rootfs.display().to_string().replace(',', ",,")
                ),
            ])
            .chain(self.config.scratch_mib.into_iter().flat_map(|_| {
                [
                    "-drive".into(),
                    format!(
                        "file={},if=virtio,format=raw,discard=unmap",
                        self.scratch().display().to_string().replace(',', ",,")
                    ),
                ]
            }))
            .chain(["-device".into(), "virtio-serial-pci,id=vs".into()])
            .chain(port_for("control", port))
            .chain(net.into_iter().flat_map(|net| port_for("net", net)))
            .collect()
    }

    fn boot(&self) -> Result<Running, BodyError> {
        std::fs::create_dir_all(&self.config.log_dir)?;
        if let Some(guest) = &self.config.guest {
            let boot = std::fs::read(&self.config.initrd)?;
            let guest = std::fs::read(guest)?;
            std::fs::write(self.initrd(), with_guest(&boot, &guest))?;
        }
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let net_listener = match self.config.network {
            Some(_) => {
                let l = TcpListener::bind("127.0.0.1:0")?;
                l.set_nonblocking(true)?;
                Some(l)
            }
            None => None,
        };
        let net_port = match &net_listener {
            Some(l) => Some(l.local_addr()?.port()),
            None => None,
        };
        if let Some(mib) = self.config.scratch_mib {
            // Empty each boot: nothing is kept from an earlier run.
            std::fs::File::create(self.scratch())?.set_len(mib * 1024 * 1024)?;
        }
        let qemu_log = self.config.log_dir.join("vm-qemu.log");
        let log_file = std::fs::File::create(&qemu_log)?;
        let mut child = Qemu(
            Command::new(&self.config.qemu)
                .args(self.qemu_args(port, net_port))
                .stdin(Stdio::null())
                .stdout(log_file.try_clone()?)
                .stderr(log_file)
                .spawn()
                .map_err(|e| BodyError::Spawn {
                    program: self.config.qemu.display().to_string(),
                    reason: e.to_string(),
                })?,
        );

        let deadline = Instant::now() + self.config.boot_timeout;
        let failed = |child: &mut Qemu, why: &str| {
            let _ = child.kill();
            let _ = child.wait();
            let log = std::fs::read_to_string(&qemu_log).unwrap_or_default();
            BodyError::Unavailable(format!(
                "the VM did not start: {why}. QEMU said: {}",
                log.trim().lines().last().unwrap_or("nothing")
            ))
        };
        let mut net_stream: Option<TcpStream> = None;
        let stream = loop {
            if let (Some(l), None) = (&net_listener, &net_stream) {
                match l.accept() {
                    Ok((s, _)) => net_stream = Some(s),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e.into()),
                }
            }
            match listener.accept() {
                Ok((stream, _)) if net_listener.is_none() || net_stream.is_some() => break stream,
                Ok((stream, _)) => {
                    // Wait for the network socket too.
                    let l = net_listener.as_ref().ok_or(BodyError::NotRunning)?;
                    l.set_nonblocking(false)?;
                    net_stream = Some(l.accept()?.0);
                    break stream;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
            if child.try_wait()?.is_some() {
                return Err(failed(&mut child, "QEMU exited"));
            }
            if Instant::now() > deadline {
                return Err(failed(&mut child, "QEMU did not connect"));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        let writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(failed(&mut child, "the guest did not answer in time"));
            }
            reader.get_ref().set_read_timeout(Some(left))?;
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => return Err(failed(&mut child, "the guest closed the connection")),
                Ok(_) if line.trim() == READY => break,
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let mut running = Running {
            child,
            reader,
            writer,
            mux: None,
        };
        let spoken = self
            .call(&mut running, Op::Ping, Duration::from_secs(30))?
            .protocol
            .unwrap_or(1);
        if spoken != protocol::PROTOCOL {
            let _ = running.child.kill();
            let _ = running.child.wait();
            return Err(BodyError::Unavailable(format!(
                "the VM's habitat-guest speaks protocol {spoken}, and this Habitat speaks {}. {}",
                protocol::PROTOCOL,
                match &self.config.guest {
                    Some(path) => format!(
                        "Rebuild {} with `cargo build --release -p habitat-guest --target {}`",
                        path.display(),
                        guest_target()
                    ),
                    None => "Update Habitat, or delete the image folder so the current image is downloaded".into(),
                }
            )));
        }
        // The host's time: certificates are checked against it.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.call(
            &mut running,
            Op::SetClock { unix_seconds: now },
            Duration::from_secs(10),
        )?;
        if let (Some(broker), Some(net)) = (self.config.network, net_stream) {
            net.set_nonblocking(false)?;
            self.call(
                &mut running,
                Op::Network {
                    port: "/dev/virtio-ports/habitat.net".into(),
                    listen: crate::netmux::GUEST_PROXY.into(),
                },
                Duration::from_secs(30),
            )?;
            running.mux = Some(crate::netmux::HostMux::start(net, broker)?);
        }
        Ok(running)
    }

    fn call(
        &self,
        running: &mut Running,
        op: Op,
        timeout: Duration,
    ) -> Result<Response, BodyError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        protocol::send(&mut running.writer, &Request { id, op })?;
        running.reader.get_ref().set_read_timeout(Some(timeout))?;
        loop {
            let response: Response = protocol::receive(&mut running.reader)?
                .ok_or_else(|| BodyError::Unavailable("the VM closed the connection".into()))?;
            if response.id != id {
                continue;
            }
            if !response.ok {
                return Err(BodyError::Guest(
                    response.error.unwrap_or_else(|| "the guest failed".into()),
                ));
            }
            return Ok(response);
        }
    }
}

/// Where the browser inside the VM listens for CDP.
pub const BROWSER_PORT: u16 = 9222;

/// Memory for a VM, in MiB, when the agent sets none. The system is read
/// from its disk as needed; memory holds the programs that run, the
/// workspace and whatever the agent writes outside it.
pub const DEFAULT_MEMORY_MIB: u32 = 384;
/// Memory for a VM that runs a browser: pages with a lot of JavaScript need it.
pub const BROWSER_MEMORY_MIB: u32 = 1024;
/// The least memory a VM may have. It boots with less, but leaves agents
/// too little to work with.
pub const MIN_MEMORY_MIB: u32 = 256;
/// A sanity limit, so a typo does not ask for a terabyte.
pub const MAX_MEMORY_MIB: u32 = 65536;

impl VmBody {
    /// Starts the browser inside the VM (Lightpanda, in the full image) as a
    /// CDP server on [`BROWSER_PORT`]. With network, its requests go through
    /// the broker like everything else.
    pub fn start_browser(&self) -> Result<(), BodyError> {
        let mut guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let running = guard.as_mut().ok_or(BodyError::NotRunning)?;
        let proxy = running
            .mux
            .is_some()
            .then(|| format!("http://{}", crate::netmux::GUEST_PROXY));
        self.call(
            running,
            Op::Browser {
                port: BROWSER_PORT,
                proxy,
            },
            Duration::from_secs(60),
        )?;
        Ok(())
    }

    /// A local socket connected to `addr` on the VM's loopback, such as the
    /// browser's CDP server.
    pub fn connect_inside(&self, addr: &str) -> Result<TcpStream, BodyError> {
        let guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let running = guard.as_ref().ok_or(BodyError::NotRunning)?;
        let mux = running.mux.as_ref().ok_or_else(|| {
            BodyError::Unavailable("the VM has no tunnel: start it with network".into())
        })?;
        Ok(mux.connect(addr)?)
    }

    /// The environment for a command: with network, the proxy variables
    /// most tools read.
    fn env(&self, extra: &[(String, String)]) -> Vec<(String, String)> {
        let mut env = Vec::new();
        if self.config.network.is_some() {
            let proxy = format!("http://{}", crate::netmux::GUEST_PROXY);
            for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
                env.push((key.to_owned(), proxy.clone()));
            }
        }
        env.extend(extra.iter().cloned());
        env
    }
}

impl VmBody {
    /// Close the broker tunnel for the remainder of this boot.
    pub fn disconnect_network(&mut self) {
        if let Some(running) = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            && let Some(mux) = running.mux.take()
        {
            mux.disconnect();
        }
        self.config.network = None;
    }

    /// Run in guest-only storage. Commands share guest state until shutdown.
    /// No host workspace files are sent or mirrored back.
    pub fn exec_private(&self, exec: &Exec) -> Result<ExecOutput, BodyError> {
        self.execute(exec, false)
    }

    fn execute(&self, exec: &Exec, mirror: bool) -> Result<ExecOutput, BodyError> {
        let mut guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let running = guard.as_mut().ok_or(BodyError::NotRunning)?;
        if let Some(dir) = &exec.dir
            && !dir
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Err(BodyError::OutsideWorkspace(dir.display().to_string()));
        }
        if mirror {
            let tar = protocol::pack(&self.workspace)?;
            self.call(
                running,
                Op::Put {
                    tar: protocol::encode(&tar),
                },
                SYNC_TIMEOUT,
            )?;
        }
        let response = self.call(
            running,
            Op::Exec {
                program: exec.program.clone(),
                args: exec.args.clone(),
                dir: exec
                    .dir
                    .as_ref()
                    .map(|d| d.display().to_string().replace('\\', "/")),
                env: self.env(&exec.env),
                stdin: exec.stdin.as_deref().map(protocol::encode),
                timeout_ms: exec.timeout.as_millis() as u64,
            },
            exec.timeout + Duration::from_secs(30),
        )?;
        if mirror {
            let back = self.call(running, Op::Get, SYNC_TIMEOUT)?;
            let tar = protocol::decode(back.tar.as_deref().unwrap_or(""))
                .map_err(BodyError::Unavailable)?;
            protocol::mirror(&tar, &self.workspace)?;
        }
        let bytes = |b: Option<String>| -> Result<Vec<u8>, BodyError> {
            protocol::decode(b.as_deref().unwrap_or("")).map_err(BodyError::Unavailable)
        };
        Ok(ExecOutput {
            code: response.code,
            stdout: bytes(response.stdout)?,
            stderr: bytes(response.stderr)?,
            timed_out: response.timed_out,
            truncated: response.truncated,
        })
    }
}

const SYNC_TIMEOUT: Duration = Duration::from_secs(120);

impl Body for VmBody {
    fn kind(&self) -> BodyKind {
        BodyKind::Vm
    }

    fn isolation(&self) -> Isolation {
        Isolation::MicroVm
    }

    fn label(&self) -> String {
        format!("vm:qemu-{}", self.config.accel.name())
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            shell: true,
            browser: false,
            gpu: false,
            cpus: self.config.cpus,
            memory_mib: self.config.memory_mib,
        }
    }

    fn workspace(&self) -> &Path {
        &self.workspace
    }

    fn start(&mut self) -> Result<(), BodyError> {
        std::fs::create_dir_all(&self.workspace)?;
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if running.is_none() {
            match self.boot() {
                Ok(booted) => *running = Some(booted),
                Err(error) => {
                    self.remove_scratch();
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn exec(&self, exec: &Exec) -> Result<ExecOutput, BodyError> {
        self.execute(exec, true)
    }

    fn shell(&self, line: &str) -> Exec {
        // The VM runs Linux, whatever the host is.
        Exec::sh(line)
    }

    fn shell_name(&self) -> &'static str {
        "sh -c"
    }

    fn stop(&mut self) -> Result<(), BodyError> {
        let mut guard = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut running) = guard.take() {
            let _ = self.call(&mut running, Op::Shutdown, Duration::from_secs(5));
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline && running.child.try_wait()?.is_none() {
                std::thread::sleep(Duration::from_millis(50));
            }
            if running.child.try_wait()?.is_none() {
                let _ = running.child.kill();
                let _ = running.child.wait();
            }
        }
        self.remove_scratch();
        Ok(())
    }
}

impl Drop for VmBody {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &Path) -> VmConfig {
        VmConfig {
            qemu: "qemu-system-x86_64".into(),
            arch: Arch::X86_64,
            kernel: dir.join("vmlinuz"),
            initrd: dir.join("boot.cpio.gz"),
            rootfs: dir.join("rootfs,1.img"),
            guest: None,
            accel: Accel::Whpx,
            memory_mib: 1024,
            cpus: 2,
            boot_timeout: Duration::from_secs(5),
            log_dir: dir.to_owned(),
            network: None,
            scratch_mib: None,
        }
    }

    #[test]
    fn a_scratch_disk_is_a_second_writable_drive_only_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let plain = VmBody::new(config(dir.path()), dir.path().join("ws"));
        assert!(
            !plain
                .qemu_args(4242, None)
                .join(" ")
                .contains("vm-scratch.img")
        );
        let mut with = config(dir.path());
        with.scratch_mib = Some(2048);
        let body = VmBody::new(with, dir.path().join("ws"));
        let args = body.qemu_args(4242, None);
        let drives: Vec<&String> = args
            .iter()
            .zip(args.iter().skip(1))
            .filter(|(flag, _)| *flag == "-drive")
            .map(|(_, value)| value)
            .collect();
        assert_eq!(drives.len(), 2, "{args:?}");
        assert!(
            drives[0].contains("readonly=on"),
            "the system disk comes first"
        );
        assert!(drives[1].contains("vm-scratch.img") && !drives[1].contains("readonly"));
    }

    #[cfg(unix)]
    #[test]
    fn a_dropped_qemu_is_stopped() {
        let qemu = Qemu(Command::new("sleep").arg("30").spawn().unwrap());
        let pid = qemu.id().to_string();
        drop(qemu);
        let alive = Command::new("kill")
            .args(["-0", &pid])
            .status()
            .unwrap()
            .success();
        assert!(
            !alive,
            "a boot that fails halfway must not leave QEMU running"
        );
    }

    #[test]
    fn a_vm_that_fails_to_boot_leaves_no_scratch_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        config.qemu = dir.path().join("no-such-qemu");
        config.scratch_mib = Some(64);
        let mut body = VmBody::new(config, dir.path().join("ws"));
        assert!(body.start().is_err());
        assert!(!dir.path().join("vm-scratch.img").exists());
    }

    #[test]
    fn the_vm_has_no_network_and_talks_over_virtio_serial() {
        let dir = tempfile::tempdir().unwrap();
        let body = VmBody::new(config(dir.path()), dir.path().join("ws"));
        let args = body.qemu_args(4242, None).join(" ");
        assert!(args.contains("-nic none"));
        assert!(args.contains("-accel whpx"));
        assert!(args.contains("console=ttyS0"));
        assert!(!args.contains("-machine"), "x86-64 keeps QEMU's default PC");
        assert!(args.contains("socket,id=control,host=127.0.0.1,port=4242"));
        assert!(args.contains("virtserialport,bus=vs.0,chardev=control,name=habitat.control"));
        assert!(
            !args.contains("habitat.net"),
            "no network port without a broker"
        );
        assert_eq!(
            args.matches("-serial chardev").count(),
            1,
            "only the console"
        );
        let with_net = body.qemu_args(4242, Some(4343)).join(" ");
        assert!(with_net.contains("port=4343"));
        assert!(with_net.contains("name=habitat.net"));
        assert!(
            args.contains("rootfs,,1.img,if=virtio,format=raw,readonly=on"),
            "the system disk is read-only, commas escaped: {args}"
        );
        assert_eq!(body.isolation(), Isolation::MicroVm);
        assert_eq!(
            body.shell("echo hi").program,
            "sh",
            "the VM runs Linux, even on a Windows host"
        );
        assert!(matches!(
            body.exec(&Exec::shell("true")),
            Err(BodyError::NotRunning)
        ));
    }

    #[test]
    fn arm_vms_use_the_virt_machine() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = config(dir.path());
        c.arch = Arch::Aarch64;
        c.accel = Accel::Hvf;
        let args = VmBody::new(c.clone(), dir.path())
            .qemu_args(1, None)
            .join(" ");
        assert!(args.contains("-machine virt -cpu host"));
        assert!(args.contains("console=ttyAMA0"));
        c.accel = Accel::Tcg;
        let args = VmBody::new(c, dir.path()).qemu_args(1, None).join(" ");
        assert!(
            args.contains("-cpu max"),
            "emulation cannot pass a CPU through"
        );
        assert_eq!(
            Arch::Aarch64.qemu(),
            format!("qemu-system-aarch64{}", std::env::consts::EXE_SUFFIX)
        );
    }

    #[test]
    fn the_guest_is_appended_as_a_second_archive() {
        let out = with_guest(b"gzip!", b"\x7fELF guest");
        assert_eq!(&out[..5], b"gzip!");
        let cpio = &out[8..];
        assert!(cpio.starts_with(b"070701"), "starts aligned to 4 bytes");
        // Header fields are 8 hex digits: mode is the second, size the seventh.
        assert_eq!(&cpio[14..22], b"000081ED");
        assert_eq!(&cpio[54..62], b"0000000A");
        let text = String::from_utf8_lossy(cpio);
        assert!(text.contains("habitat-guest\0"));
        assert!(text.contains("\x7fELF guest"));
        assert!(text.contains("TRAILER!!!"));
        assert!(out.len().is_multiple_of(4));
    }

    #[test]
    fn only_linux_programs_are_taken_as_the_guest() {
        let dir = tempfile::tempdir().unwrap();
        let elf = dir.path().join("elf");
        let exe = dir.path().join("exe");
        std::fs::write(&elf, b"\x7fELF...").unwrap();
        std::fs::write(&exe, b"MZ...").unwrap();
        assert!(is_linux_program(&elf));
        assert!(!is_linux_program(&exe));
        assert!(!is_linux_program(&dir.path().join("missing")));
    }

    #[test]
    fn a_missing_image_says_how_to_build_it() {
        let dir = tempfile::tempdir().unwrap();
        let err = VmConfig::find(dir.path(), dir.path()).unwrap_err();
        assert!(err.to_string().contains("images/build.sh"), "{err}");
    }

    /// Boots a real VM. Needs QEMU and an image in `HABITAT_TEST_VM_IMAGES`.
    #[test]
    #[ignore = "boots a VM; run with HABITAT_TEST_VM_IMAGES=<dir> cargo test -- --ignored"]
    fn a_real_vm_runs_commands_on_a_mirrored_workspace() {
        let images = PathBuf::from(std::env::var("HABITAT_TEST_VM_IMAGES").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("from-host.txt"), "hello vm").unwrap();
        let mut config = VmConfig::find(&images, dir.path()).unwrap();
        config.boot_timeout = Duration::from_secs(300);
        // The smallest VM Habitat allows must still boot the image and run Python.
        config.memory_mib = MIN_MEMORY_MIB;
        let mut body = VmBody::new(config, &workspace);
        body.start().unwrap();
        let out = body
            .exec_private(&Exec::sh(
                "test ! -f from-host.txt && echo ok > private.txt",
            ))
            .unwrap();
        assert!(out.success());
        assert!(!workspace.join("private.txt").exists());
        assert!(
            body.exec_private(&Exec::sh("test -s private.txt"))
                .unwrap()
                .success()
        );
        let out = body
            .exec(
                &body.shell(
                    "cat from-host.txt; uname -s; echo made > from-vm.txt; rm from-host.txt",
                ),
            )
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("hello vm") && text.contains("Linux"),
            "{text}"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.join("from-vm.txt")).unwrap(),
            "made\n"
        );
        assert!(
            !workspace.join("from-host.txt").exists(),
            "deletes come back too"
        );
        let tools = body
            .exec(
                &body.shell("python3 -c 'print(6*7)' && git --version && curl --version | head -1"),
            )
            .unwrap();
        let tools = String::from_utf8_lossy(&tools.stdout);
        assert!(
            tools.contains("42") && tools.contains("git version") && tools.contains("curl"),
            "{tools}"
        );
        // Python's whole standard library, home in the workspace, and the
        // host's date (ARM VMs boot in 1970 without it).
        let env = body
            .exec(&body.shell(
                "python3 -c 'import json, sqlite3, urllib.request; print(json.dumps(7))' && echo $HOME && date +%Y",
            ))
            .unwrap();
        let env = String::from_utf8_lossy(&env.stdout);
        let lines: Vec<&str> = env.lines().collect();
        assert_eq!(lines.first(), Some(&"7"), "{env}");
        assert_eq!(lines.get(1), Some(&"/workspace"), "{env}");
        assert!(
            lines.get(2).and_then(|y| y.parse::<u32>().ok()) >= Some(2026),
            "the VM has the host's date: {env}"
        );
        // A file the host already had keeps its time, and a script made
        // runnable in one command still runs in the next.
        let made_at = std::fs::metadata(workspace.join("from-vm.txt"))
            .unwrap()
            .modified()
            .unwrap();
        let chmod = body
            .exec(&body.shell("printf 'echo ran' > run.sh && chmod +x run.sh"))
            .unwrap();
        assert!(chmod.success());
        let ran = body.exec(&body.shell("./run.sh")).unwrap();
        assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), "ran");
        assert_eq!(
            std::fs::metadata(workspace.join("from-vm.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            made_at,
            "unchanged files are not rewritten"
        );
        let net = body.exec(&body.shell("ls /sys/class/net")).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&net.stdout).trim(),
            "lo",
            "no network card"
        );
        body.stop().unwrap();
    }

    /// Boots a VM with network through a broker. Needs QEMU and an image.
    /// Docker and Compose in a real VM, offline: an image made in the VM
    /// from its own busybox, and a Compose file written for a bridge network.
    #[test]
    #[ignore = "boots a VM; run with HABITAT_TEST_VM_IMAGES=<dir> cargo test -- --ignored"]
    fn a_real_vm_runs_compose_services_on_its_scratch_disk() {
        let images = PathBuf::from(std::env::var("HABITAT_TEST_VM_IMAGES").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let mut config = VmConfig::find(&images, dir.path()).unwrap();
        config.boot_timeout = Duration::from_secs(300);
        config.memory_mib = 1024;
        config.scratch_mib = Some(4096);
        let mut body = VmBody::new(config, dir.path().join("ws"));
        body.start().unwrap();
        let scratch = dir.path().join("vm-scratch.img");
        assert_eq!(std::fs::metadata(&scratch).unwrap().len(), 4096 << 20);
        let compose = "services:\n  web:\n    image: local/busybox\n    command: [\"busybox\", \"sh\", \"-c\", \"mkdir -p /www && echo served > /www/index.html && busybox httpd -f -p 8080 -h /www\"]\n    ports: [\"8080:8080\"]\n    networks: [back]\n  client:\n    image: local/busybox\n    depends_on: [web]\n    command: [\"busybox\", \"sh\", \"-c\", \"sleep 2; busybox wget -qO- http://web:8080/\"]\n    networks:\n      back:\n        aliases: [frontdoor]\nnetworks:\n  back: {}\n";
        let script = format!(
            "set -e\n\
             habitat-docker start\n\
             mkdir -p /tmp/bb/bin && cp /bin/busybox /tmp/bb/bin/ && ln -s busybox /tmp/bb/bin/sh\n\
             tar -C /tmp/bb -c . | docker import - local/busybox >/dev/null\n\
             mkdir -p /tmp/app && cd /tmp/app\n\
             printf '%s' '{compose}' > compose.yaml\n\
             override=$(habitat-docker host-network)\n\
             docker compose -f compose.yaml -f \"$override\" up -d web\n\
             docker compose -f compose.yaml -f \"$override\" run --rm client\n\
             grep -q frontdoor /etc/hosts && echo alias-ok\n\
             other=$(habitat-docker host-network -f compose.yaml -p other)\n\
             [ \"$other\" != \"$override\" ] && [ -f \"$override\" ] && echo one-file-per-project\n\
             docker compose -f compose.yaml -f \"$override\" down\n"
        );
        let out = body
            .exec_private(&Exec::sh(&script).timeout(Duration::from_secs(900)))
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("is running"), "{stdout}");
        assert!(stdout.contains("served"), "{stdout}\n{stderr}");
        assert!(stdout.contains("alias-ok"), "{stdout}");
        assert!(stdout.contains("one-file-per-project"), "{stdout}");
        body.stop().unwrap();
        assert!(!scratch.exists(), "the scratch disk is deleted with the VM");
    }

    /// Without a scratch disk, Docker says what is missing.
    #[test]
    #[ignore = "boots a VM; run with HABITAT_TEST_VM_IMAGES=<dir> cargo test -- --ignored"]
    fn a_real_vm_without_a_scratch_disk_explains_why_docker_does_not_start() {
        let images = PathBuf::from(std::env::var("HABITAT_TEST_VM_IMAGES").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let mut config = VmConfig::find(&images, dir.path()).unwrap();
        config.boot_timeout = Duration::from_secs(300);
        let mut body = VmBody::new(config, dir.path().join("ws"));
        body.start().unwrap();
        let out = body
            .exec_private(&Exec::sh("habitat-docker start"))
            .unwrap();
        assert!(!out.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("no scratch disk"));
    }

    #[test]
    #[ignore = "boots a VM; run with HABITAT_TEST_VM_IMAGES=<dir> cargo test -- --ignored"]
    fn a_real_vm_reaches_only_what_the_broker_allows() {
        use std::io::{Read, Write};
        let images = PathBuf::from(std::env::var("HABITAT_TEST_VM_IMAGES").unwrap());
        // A web server on the host, and a broker that allows only it.
        let site = TcpListener::bind("127.0.0.1:0").unwrap();
        let site_port = site.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in site.incoming() {
                let mut s = s.unwrap();
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 11\r\nconnection: close\r\n\r\nhello agent");
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("egress.jsonl");
        let mut proxy_config =
            habitat_broker::ProxyConfig::new(habitat_broker::EgressPolicy::allow(["127.0.0.1"]));
        proxy_config.log = Some(log.clone());
        let proxy = habitat_broker::Proxy::start(proxy_config).unwrap();
        let mut config = VmConfig::find(&images, dir.path()).unwrap();
        config.boot_timeout = Duration::from_secs(300);
        config.network = Some(proxy.port());
        let mut body = VmBody::new(config, dir.path().join("ws"));
        body.start().unwrap();
        let ok = body
            .exec(&body.shell(&format!("curl -s http://127.0.0.1:{site_port}/")))
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&ok.stdout), "hello agent", "{ok:?}");
        let blocked = body
            .exec(&body.shell("curl -sf http://example.com/ 2>&1; echo exit=$?"))
            .unwrap();
        let text = String::from_utf8_lossy(&blocked.stdout);
        assert!(!text.contains("exit=0"), "{text}");
        body.stop().unwrap();
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains("\"host\":\"example.com\"") && logged.contains("\"allowed\":false"),
            "{logged}"
        );
    }

    /// Docker pulls real images through the broker, with only the container
    /// registries allowed. Needs internet as well as an image, and
    /// HABITAT_TEST_INTERNET=1: registries limit anonymous pulls, so it is
    /// not part of the offline VM tests.
    #[test]
    #[ignore = "boots a VM and pulls from Docker Hub and Quay; see the doc comment"]
    fn a_real_vm_pulls_images_through_the_broker() {
        if std::env::var("HABITAT_TEST_INTERNET").is_err() {
            eprintln!("skipped: HABITAT_TEST_INTERNET is not set");
            return;
        }
        let images = PathBuf::from(std::env::var("HABITAT_TEST_VM_IMAGES").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("egress.jsonl");
        let mut proxy_config =
            habitat_broker::ProxyConfig::new(habitat_broker::EgressPolicy::container_registries());
        proxy_config.log = Some(log.clone());
        let proxy = habitat_broker::Proxy::start(proxy_config).unwrap();
        let mut config = VmConfig::find(&images, dir.path()).unwrap();
        config.boot_timeout = Duration::from_secs(300);
        config.memory_mib = 1024;
        config.scratch_mib = Some(4096);
        config.network = Some(proxy.port());
        let mut body = VmBody::new(config, dir.path().join("ws"));
        body.start().unwrap();
        let script = "set -e\n\
             habitat-docker start\n\
             docker pull -q busybox:1.37\n\
             docker pull -q quay.io/prometheus/busybox:latest\n\
             docker run --rm --network host busybox:1.37 echo from-docker-hub\n\
             docker run --rm --network host quay.io/prometheus/busybox:latest echo from-quay\n\
             curl -sf https://example.com/ >/dev/null && echo leaked || echo blocked\n";
        let out = body
            .exec(&Exec::sh(script).timeout(Duration::from_secs(900)))
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        body.stop().unwrap();
        let logged = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(out.success(), "{stdout}\n{stderr}\n{logged}");
        assert!(
            stdout.contains("from-docker-hub") && stdout.contains("from-quay"),
            "{stdout}"
        );
        assert!(
            stdout.contains("blocked"),
            "only registries are reachable: {stdout}"
        );
    }

    /// Drives Lightpanda inside a real VM. Needs an image built with
    /// LIGHTPANDA set, in HABITAT_TEST_VM_IMAGES, and HABITAT_TEST_BROWSER=1.
    #[test]
    #[ignore = "boots a VM with a browser; see the doc comment"]
    fn a_real_vm_runs_a_browser_through_the_broker() {
        use std::io::{Read, Write};
        if std::env::var("HABITAT_TEST_BROWSER").is_err() {
            eprintln!("skipped: HABITAT_TEST_BROWSER is not set");
            return;
        }
        let images = PathBuf::from(std::env::var("HABITAT_TEST_VM_IMAGES").unwrap());
        let site = TcpListener::bind("127.0.0.1:0").unwrap();
        let site_port = site.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in site.incoming() {
                let mut s = s.unwrap();
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let page = "<html><head><title>Static</title></head><body><p id=x>before</p>\
                    <script>document.title='Rendered by JS';document.getElementById('x').textContent='after';</script></body></html>";
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}",
                    page.len()
                );
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let proxy = habitat_broker::Proxy::start(habitat_broker::ProxyConfig::new(
            habitat_broker::EgressPolicy::allow(["127.0.0.1"]),
        ))
        .unwrap();
        let mut config = VmConfig::find(&images, dir.path()).unwrap();
        config.boot_timeout = Duration::from_secs(300);
        config.memory_mib = BROWSER_MEMORY_MIB;
        config.network = Some(proxy.port());
        let mut body = VmBody::new(config, dir.path().join("ws"));
        body.start().unwrap();
        body.start_browser().unwrap();
        let stream = body
            .connect_inside(&format!("127.0.0.1:{BROWSER_PORT}"))
            .unwrap();
        let mut cdp =
            crate::cdp::Cdp::connect(&format!("ws://127.0.0.1:{BROWSER_PORT}/"), stream).unwrap();
        cdp.open_page().unwrap();
        cdp.navigate(
            &format!("http://127.0.0.1:{site_port}/"),
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(cdp.eval("document.title").unwrap(), "Rendered by JS");
        assert_eq!(
            cdp.eval("document.getElementById('x').textContent")
                .unwrap(),
            "after"
        );
        body.stop().unwrap();
    }
}
