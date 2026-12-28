// What the VM borrows from this Mac: its user's SSH agent, the certificates they trust and their proxies, all
// read in macos.rs.
//
// Privileged containers could reach whatever listens on the Mac's side of the vsock, so nothing does. Instead
// one connection from here is always open, and the guest's agent says on it what it needs next.
use crate::daemon::control_call;
use crate::macos::{self, Route};
use crate::relay;
use crate::vm::Vm;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::watch;

const PORT_LEND: u32 = 1030;
const RETRY: Duration = Duration::from_secs(1);
const CONNECT: Duration = Duration::from_secs(5);

type Certificates = watch::Receiver<Option<Arc<str>>>;
type Link = BufReader<UnixStream>;

pub struct Lender {
    /// None until they've been read.
    certificates: Certificates,
    proxies: watch::Receiver<bool>,
}

/// Starts to read what macOS has, and follows it from then on.
pub fn start() -> Lender {
    let (tell_certificates, certificates) = watch::channel(None::<Arc<str>>);
    let changed = macos::changes(&[macos::CERTIFICATES_CHANGED]);
    tokio::spawn(async move {
        loop {
            let now = macos::read_certificates().await;
            tell_certificates.send_if_modified(|c| {
                // If they can't be read, what was known stays.
                let new = now.or_else(|| c.is_none().then(String::new)).filter(|n| c.as_deref() != Some(n));
                new.map(|n| *c = Some(n.into())).is_some()
            });
            changed.notified().await;
        }
    });
    let changed = macos::changes(&macos::PROXIES_CHANGED);
    let (tell_proxies, proxies) = watch::channel(macos::proxies_on());
    tokio::spawn(async move {
        loop {
            changed.notified().await;
            macos::network_changed();
            let now = macos::proxies_on();
            tell_proxies.send_if_modified(|on| std::mem::replace(on, now) != now);
        }
    });
    Lender { certificates, proxies }
}

impl Lender {
    /// Whether macOS has a proxy. The guest is told when that changes after this.
    pub fn proxies(&mut self) -> bool {
        *self.proxies.borrow_and_update()
    }

    pub async fn serve(mut self, vm: Arc<Vm>) {
        tokio::spawn(answer_calls(vm.clone(), self.certificates.clone()));
        // The guest asks for the first ones itself.
        let _ = self.certificates.wait_for(Option::is_some).await;
        loop {
            let news = tokio::select! {
                Ok(()) = self.certificates.changed() => "certificates".to_string(),
                Ok(()) = self.proxies.changed() => format!("proxies {}", self.proxies()),
                else => return,
            };
            while let Err(e) = control_call(&vm, &news).await {
                eprintln!("the VM hasn't heard about this Mac's {news} yet: {e}");
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

async fn answer_calls(vm: Arc<Vm>, certificates: Certificates) {
    loop {
        if let Ok(link) = vm.connect(PORT_LEND).await {
            let (mut link, mut what) = (BufReader::new(link), String::new());
            if link.read_line(&mut what).await.is_ok_and(|n| n > 0) {
                tokio::spawn(answer(link, what, certificates.clone()));
                continue;
            }
        }
        tokio::time::sleep(RETRY).await;
    }
}

async fn answer(mut link: Link, what: String, mut certificates: Certificates) -> Option<()> {
    let what = what.trim_end();
    match what.split_once(' ').unwrap_or((what, "")) {
        ("ssh", _) => relay::tunnel(macos::ssh_agent().await?, link, relay::at_once, relay::as_is).await.ok(),
        ("ssh-path", _) => link.write_all(format!("{}\n", macos::ssh_auth_sock()?).as_bytes()).await.ok(),
        ("certificates", _) => {
            let all = certificates.wait_for(Option::is_some).await.ok()?.clone()?;
            link.write_all(format!("{}\n{all}", all.len()).as_bytes()).await.ok()?;
            // The guest hangs up when it has them.
            link.read_line(&mut String::new()).await.ok().map(drop)
        }
        ("proxy", url) => lend_proxy(link, url.to_string()).await,
        ("look-up", name) => {
            // The dot at the end keeps macOS from trying the name below its search domains.
            let found = tokio::time::timeout(CONNECT, tokio::net::lookup_host((format!("{name}."), 0))).await.ok()?.ok()?;
            let all: Vec<String> = found.map(|a| a.ip().to_string()).collect();
            link.write_all(format!("{}\n", all.join(" ")).as_bytes()).await.ok()
        }
        _ => None,
    }
}

fn on_this_mac(host: &str) -> bool {
    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

/// Says how macOS would get to a URL, the best way first, like `http=127.0.0.1:3128 direct`. If that's a proxy, this
/// connection then leads to it: VPNs often let the Mac's own programs through but not a VM, and a proxy can listen on
/// this Mac only. But macOS keeps us from the local network until its user allows it, so what we can't reach the VM
/// can try: `http:proxy.corp:3128`.
async fn lend_proxy(mut link: Link, url: String) -> Option<()> {
    let routes = tokio::task::spawn_blocking(move || macos::routes(&url)).await.ok()?;
    let (mut ways, mut here) = (Vec::new(), None);
    for route in routes {
        let (kind, host, port) = match route {
            Route::Direct => {
                ways.push("direct".to_string());
                continue;
            }
            Route::Http(host, port) => ("http", host, port),
            Route::Socks(host, port) => ("socks", host, port),
        };
        if let Ok(Ok(s)) = tokio::time::timeout(CONNECT, TcpStream::connect((host.as_str(), port))).await {
            ways.push(format!("{kind}={host}:{port}"));
            here = Some(s);
            // There's only one connection to lend.
            break;
        }
        ways.push(if on_this_mac(&host) { format!("off:{host}:{port}") } else { format!("{kind}:{host}:{port}") });
    }
    link.write_all(format!("{}\n", ways.join(" ")).as_bytes()).await.ok()?;
    relay::tunnel(here?, link, relay::at_once, relay::as_is).await.ok()
}
