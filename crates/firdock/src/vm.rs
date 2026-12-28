// Linux VM on Virtualization.framework. All VM calls run on one serial dispatch queue.
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::{define_class, msg_send, AnyThread, ClassType, DefinedClass};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSFileHandle, NSString, NSURL};
use crate::network::{self, Network};
use objc2_virtualization::*;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use tokio::net::UnixStream;
use tokio::sync::{oneshot, watch};

pub struct Config {
    pub kernel: String,
    pub rootfs: String,
    pub data: String,
    pub config_dir: String,
    pub console_log: String,
    pub mac: String,
    pub cpus: usize,
    pub memory: u64,
    pub format_data: bool,
    pub fast_disk: bool,
    pub repair: bool,
    /// Someone is already waiting for Docker, so it starts along with the VM.
    pub docker: bool,
    pub docker_sock: String,
    /// macOS has a proxy.
    pub proxies: bool,
    /// Its own network, if it has one.
    pub network: Option<Network>,
}

// Linux starts with 384 MB, and the guest's agent adds the rest of the VM's memory when it's needed, each
// block with its own bookkeeping (image/kernel/patches): macOS never gets back what the VM has once used.
// `rcu_expedited` takes about 90 ms off Docker's start, which changes the network setup a hundred times.
// Lower numbers here are measured savings.
// Without `hugetlb`, for which Docker has no option: containerd can't read its counters, and says so in the log
// four times whenever something asks for a container's statistics.
const KERNEL_ARGS: &str = "console=hvc0 root=/dev/vda rootfstype=ext4 ro rootwait=5 init=/sbin/firdock-init quiet \
panic=1 swiotlb=noforce transparent_hugepage=madvise init_on_alloc=0 mem=384M memory_hotplug.memmap_on_memory=1 \
dhash_entries=131072 ihash_entries=65536 thash_entries=8192 rcupdate.rcu_expedited=1 nf_conntrack.hashsize=32768 cgroup_disable=hugetlb";

const SEND_BUFFER: libc::c_int = 256 * 1024;

/// The socket where Rosetta asks for what it has translated before. The guest's agent answers there
/// (crates/agent/src/rosetta.rs), and its kernel knows the name too.
const ROSETTA_CACHE: &str = "firdock-rosetta";

struct SendBox<T>(T);
unsafe impl<T> Send for SendBox<T> {}
impl<T> SendBox<T> {
    fn get(self) -> T {
        self.0
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this class doesn't implement Drop.
    #[unsafe(super(NSObject))]
    #[ivars = watch::Sender<bool>]
    struct OnStop;

    unsafe impl NSObjectProtocol for OnStop {}

    unsafe impl VZVirtualMachineDelegate for OnStop {
        #[unsafe(method(guestDidStopVirtualMachine:))]
        fn guest_did_stop(&self, _vm: &VZVirtualMachine) {
            self.ivars().send_replace(true);
        }

        #[unsafe(method(virtualMachine:didStopWithError:))]
        fn did_stop_with_error(&self, _vm: &VZVirtualMachine, e: &NSError) {
            eprintln!("VM stopped: {}", err(e));
            self.ivars().send_replace(true);
        }
    }
);

impl OnStop {
    fn new(stopped: watch::Sender<bool>) -> Retained<OnStop> {
        let this = OnStop::alloc().set_ivars(stopped);
        unsafe { msg_send![super(this), init] }
    }
}

pub struct Vm {
    vm: Mutex<SendBox<Retained<VZVirtualMachine>>>,
    queue: DispatchRetained<DispatchQueue>,
    stopped: watch::Receiver<bool>,
    // The VM only keeps a weak reference to its delegate.
    _on_stop: SendBox<Retained<OnStop>>,
}
unsafe impl Send for Vm {}
unsafe impl Sync for Vm {}

fn url(path: &str) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(path))
}

fn err(e: &NSError) -> String {
    e.localizedDescription().to_string()
}

fn disk(path: &str, read_only: bool, sync: VZDiskImageSynchronizationMode) -> Result<Retained<VZVirtioBlockDeviceConfiguration>, String> {
    unsafe {
        let attachment = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_cachingMode_synchronizationMode_error(
            VZDiskImageStorageDeviceAttachment::alloc(),
            &url(path),
            read_only,
            VZDiskImageCachingMode::Cached,
            sync,
        )
        .map_err(|e| format!("{path}: {}", err(&e)))?;
        Ok(VZVirtioBlockDeviceConfiguration::initWithAttachment(
            VZVirtioBlockDeviceConfiguration::alloc(),
            &attachment,
        ))
    }
}

fn share(tag: &str, share: &VZDirectoryShare) -> Retained<VZVirtioFileSystemDeviceConfiguration> {
    unsafe {
        let d = VZVirtioFileSystemDeviceConfiguration::initWithTag(
            VZVirtioFileSystemDeviceConfiguration::alloc(),
            &NSString::from_str(tag),
        );
        d.setShare(Some(share));
        d
    }
}

fn rosetta() -> Result<Retained<VZLinuxRosettaDirectoryShare>, Retained<NSError>> {
    unsafe {
        let r = VZLinuxRosettaDirectoryShare::initWithError(VZLinuxRosettaDirectoryShare::alloc())?;
        let name = NSString::from_str(ROSETTA_CACHE);
        let cache = VZLinuxRosettaAbstractSocketCachingOptions::initWithName_error(VZLinuxRosettaAbstractSocketCachingOptions::alloc(), &name)?;
        r.setOptions(Some(&cache));
        Ok(r)
    }
}

fn configuration(c: &Config) -> Result<Retained<VZVirtualMachineConfiguration>, String> {
    unsafe {
        let cfg = VZVirtualMachineConfiguration::new();
        let boot = VZLinuxBootLoader::initWithKernelURL(VZLinuxBootLoader::alloc(), &url(&c.kernel));
        let format = if c.format_data { " firdock.format" } else { "" };
        // For tuning experiments: FIRDOCK_KERNEL_ARGS_EXTRA="mem=640M".
        let extra = std::env::var("FIRDOCK_KERNEL_ARGS_EXTRA").map(|e| format!(" {e}")).unwrap_or_default();
        let docker = if c.docker { " firdock.docker" } else { "" };
        let repair = if c.repair { " firdock.repair" } else { "" };
        // For containers that get Docker's socket by this path (crates/agent/src/macsock.rs).
        let sock = c.docker_sock.replace('\\', "\\134").replace(' ', "\\040").replace('"', "\\042");
        let proxies = if c.proxies { " firdock.proxies" } else { "" };
        let own = c.network.as_ref().map(|n| format!(" firdock.net={}", n.vm())).unwrap_or_default();
        boot.setCommandLine(&NSString::from_str(&format!("{KERNEL_ARGS} firdock.sock={sock}{format}{repair}{docker}{proxies}{own}{extra}")));
        cfg.setBootLoader(Some(&boot));
        cfg.setCPUCount(c.cpus);
        cfg.setMemorySize(c.memory);

        let log = crate::log::open(&c.console_log).map_err(|e| format!("{}: {e}", c.console_log))?;
        let null = std::fs::File::open("/dev/null").map_err(|e| e.to_string())?;
        let read = NSFileHandle::initWithFileDescriptor_closeOnDealloc(NSFileHandle::alloc(), null.into_raw_fd(), true);
        let write = NSFileHandle::initWithFileDescriptor_closeOnDealloc(NSFileHandle::alloc(), log.into_raw_fd(), true);
        let attachment = VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
            VZFileHandleSerialPortAttachment::alloc(),
            Some(&read),
            Some(&write),
        );
        let console = VZVirtioConsoleDeviceSerialPortConfiguration::new();
        console.setAttachment(Some(&attachment));
        cfg.setSerialPorts(&NSArray::from_retained_slice(&[console.into_super()]));

        // `full` keeps every flushed write even if the power is cut. `fsync` leaves the last ones in the
        // drive's own cache, which makes each flush about 13 times faster.
        let sync = match c.fast_disk {
            true => VZDiskImageSynchronizationMode::Fsync,
            false => VZDiskImageSynchronizationMode::Full,
        };
        cfg.setStorageDevices(&NSArray::from_retained_slice(&[
            disk(&c.rootfs, true, VZDiskImageSynchronizationMode::Full)?.into_super(),
            disk(&c.data, false, sync)?.into_super(),
        ]));

        let mac = VZMACAddress::initWithString(VZMACAddress::alloc(), &NSString::from_str(&c.mac)).ok_or("invalid MAC address")?;
        let net = VZVirtioNetworkDeviceConfiguration::new();
        net.setAttachment(Some(&network::attachment(c.network.as_ref())));
        net.setMACAddress(&mac);
        cfg.setNetworkDevices(&NSArray::from_retained_slice(&[net.into_super()]));

        cfg.setEntropyDevices(&NSArray::from_retained_slice(&[VZVirtioEntropyDeviceConfiguration::new().into_super()]));
        cfg.setSocketDevices(&NSArray::from_retained_slice(&[VZVirtioSocketDeviceConfiguration::new().into_super()]));

        let names = ["Users", "Volumes", "private"];
        let keys: Vec<Retained<NSString>> = names.iter().map(|n| NSString::from_str(n)).collect();
        let dirs: Vec<Retained<VZSharedDirectory>> = names
            .iter()
            .map(|n| VZSharedDirectory::initWithURL_readOnly(VZSharedDirectory::alloc(), &url(&format!("/{n}")), false))
            .collect();
        let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
        let dir_refs: Vec<&VZSharedDirectory> = dirs.iter().map(|d| &**d).collect();
        let map = NSDictionary::from_slices(&key_refs, &dir_refs);
        let mac_share = VZMultipleDirectoryShare::initWithDirectories(VZMultipleDirectoryShare::alloc(), &map);
        let config_dir = VZSharedDirectory::initWithURL_readOnly(VZSharedDirectory::alloc(), &url(&c.config_dir), true);
        let config_share = VZSingleDirectoryShare::initWithDirectory(VZSingleDirectoryShare::alloc(), &config_dir);
        let mut shares = vec![
            share("mac", mac_share.as_super()).into_super(),
            share("firdock", config_share.as_super()).into_super(),
        ];
        if VZLinuxRosettaDirectoryShare::availability() == VZLinuxRosettaAvailability::Installed {
            match rosetta() {
                Ok(r) => shares.push(share("rosetta", r.as_super()).into_super()),
                Err(e) => eprintln!("Rosetta unavailable: {}", err(&e)),
            }
        } else {
            eprintln!("Rosetta is not installed, so x86 containers are slow and x86 machines won't run. Install it with: softwareupdate --install-rosetta");
        }
        cfg.setDirectorySharingDevices(&NSArray::from_retained_slice(&shares));

        cfg.validateWithError().map_err(|e| err(&e))?;
        Ok(cfg)
    }
}

impl Vm {
    pub async fn start(c: &Config) -> Result<Arc<Vm>, String> {
        let cfg = configuration(c)?;
        let queue = DispatchQueue::new("firdock.vm", None);
        let (tx, rx) = oneshot::channel();
        let tx = Mutex::new(Some(tx));
        let vm = unsafe { VZVirtualMachine::initWithConfiguration_queue(VZVirtualMachine::alloc(), &cfg, &queue) };
        let (stopped_tx, stopped) = watch::channel(false);
        let on_stop = OnStop::new(stopped_tx);
        let delegate = SendBox(on_stop.clone());
        let this = Arc::new(Vm { vm: Mutex::new(SendBox(vm)), queue, stopped, _on_stop: SendBox(on_stop) });
        let t = this.clone();
        this.queue.exec_async(move || unsafe {
            let delegate = delegate.get();
            t.current().setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            let done = RcBlock::new(move |e: *mut NSError| {
                let r = if e.is_null() { Ok(()) } else { Err(err(&*e)) };
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(r);
                }
            });
            t.current().startWithCompletionHandler(&done);
        });
        rx.await.map_err(|e| e.to_string())??;
        Ok(this)
    }

    fn current(&self) -> Retained<VZVirtualMachine> {
        self.vm.lock().unwrap().0.clone()
    }

    pub async fn connect(&self, port: u32) -> Result<UnixStream, String> {
        let (tx, rx) = oneshot::channel();
        let tx = Mutex::new(Some(tx));
        let vm = SendBox(self.current());
        self.queue.exec_async(move || unsafe {
            let vm = vm.get();
            let devices = vm.socketDevices();
            let Some(dev) = devices.firstObject().and_then(|d| d.downcast::<VZVirtioSocketDevice>().ok()) else {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(Err("no socket device".to_string()));
                }
                return;
            };
            let done = RcBlock::new(move |conn: *mut VZVirtioSocketConnection, e: *mut NSError| {
                let r = if e.is_null() {
                    // The dup outlives the connection object, which closes its own descriptor.
                    let fd = libc::dup((*conn).fileDescriptor());
                    if fd < 0 { Err("dup failed".to_string()) } else { Ok(OwnedFd::from_raw_fd(fd)) }
                } else {
                    Err(err(&*e))
                };
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(r);
                }
            });
            dev.connectToPort_completionHandler(port, &done);
        });
        let fd = rx.await.map_err(|e| e.to_string())??;
        // The default is 8 KB, which makes sending to the VM about half as fast.
        let size: libc::c_int = SEND_BUFFER;
        unsafe { libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, (&raw const size).cast(), std::mem::size_of_val(&size) as u32) };
        let s = std::os::unix::net::UnixStream::from(fd);
        s.set_nonblocking(true).map_err(|e| e.to_string())?;
        UnixStream::from_std(s).map_err(|e| e.to_string())
    }

    /// Returns once macOS has reported that the VM stopped.
    pub async fn stopped(&self) {
        let _ = self.stopped.clone().wait_for(|s| *s).await;
    }

    pub async fn running(&self) -> bool {
        let (tx, rx) = oneshot::channel();
        let vm = SendBox(self.current());
        self.queue.exec_async(move || unsafe {
            let _ = tx.send(vm.get().state() == VZVirtualMachineState::Running);
        });
        rx.await.unwrap_or(false)
    }

    pub async fn force_stop(&self) {
        let (tx, rx) = oneshot::channel();
        let tx = Mutex::new(Some(tx));
        let vm = SendBox(self.current());
        self.queue.exec_async(move || unsafe {
            let done = RcBlock::new(move |_: *mut NSError| {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
            });
            vm.get().stopWithCompletionHandler(&done);
        });
        let _ = rx.await;
    }
}

pub fn supported() -> bool {
    unsafe { VZVirtualMachine::isSupported() }
}

pub fn new_mac() -> String {
    unsafe { VZMACAddress::randomLocallyAdministeredAddress().string().to_string() }
}

