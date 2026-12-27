// What macOS already knows and Docker should too: its user's SSH agent, the certificates they trust and their
// proxies. All of it is read here and nowhere else. FIRDOCK_MAC_SETTINGS names a folder that takes macOS's
// place, so that tests never touch the real settings or the keychain.
use block2::{Block, RcBlock};
use dispatch2::DispatchQueue;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSData, NSDataBase64EncodingOptions, NSDictionary, NSNumber, NSString, NSURL};
use std::ffi::{c_char, c_int, c_void, CString, OsStr};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UnixStream;
use tokio::sync::Notify;

const PATIENCE: Duration = Duration::from_secs(5);
const PROXY_FILE_SECS: f64 = 5.0;
/// How soon to try again if a proxy file couldn't be loaded.
const PROXY_FILE_AGAIN: Duration = Duration::from_secs(60);

type Ref = *const c_void;
type Settings = NSDictionary<NSString, AnyObject>;

fn test_folder() -> Option<PathBuf> {
    std::env::var_os("FIRDOCK_MAC_SETTINGS").filter(|d| !d.is_empty()).map(PathBuf::from)
}

async fn output<S: AsRef<OsStr>>(program: impl AsRef<OsStr>, args: &[S]) -> Option<String> {
    let mut c = Command::new(program);
    c.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    let run = tokio::task::spawn_blocking(move || c.output());
    let out = tokio::time::timeout(PATIENCE, run).await.ok()?.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

// ---- SSH agent

/// The agent that ssh's settings name, if they do.
fn identity_agent(settings: &str) -> Option<String> {
    match settings.lines().find_map(|l| l.strip_prefix("identityagent "))? {
        "none" | "SSH_AUTH_SOCK" => None,
        path => match path.strip_prefix('$') {
            Some(name) => std::env::var(name.trim_matches(['{', '}'])).ok(),
            None => Some(path.to_string()),
        },
    }
}

/// Where this Mac's programs find its SSH agent.
pub fn ssh_auth_sock() -> Option<String> {
    std::env::var("SSH_AUTH_SOCK").ok()
}

/// A connection to the SSH agent that `ssh` uses on this Mac.
pub async fn ssh_agent() -> Option<UnixStream> {
    let test = test_folder();
    // 1Password and Secretive are mostly named in ~/.ssh/config, which wins over the variable for ssh too. Where
    // the container wants to go isn't known, so what's set for single hosts doesn't count.
    let mut ssh = vec!["-G".into()];
    if let Some(d) = &test {
        ssh.extend(["-F".into(), d.join("ssh-config").into_os_string()]);
    }
    ssh.push("any-host.invalid".into());
    let named = output("/usr/bin/ssh", &ssh).await.and_then(|s| identity_agent(&s));
    for path in named.into_iter().chain(ssh_auth_sock()) {
        if let Ok(s) = UnixStream::connect(path).await {
            return Some(s);
        }
    }
    // Only programs started from the desktop have the variable, and the agent it names can be gone.
    let launchd = match test {
        Some(d) => std::fs::read_to_string(d.join("launchd-ssh-auth-sock")).ok(),
        None => output("/bin/launchctl", &["getenv", "SSH_AUTH_SOCK"]).await,
    };
    UnixStream::connect(launchd?.trim()).await.ok()
}

// ---- Certificates

const USER: u32 = 0;
const ADMIN: u32 = 1;
const TRUST_ROOT: i64 = 1;
const TRUST_AS_ROOT: i64 = 2;
const DENY: i64 = 3;

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecPolicyAppleSSL: &'static NSString;
    static kSecPolicyOid: &'static NSString;
    fn SecTrustSettingsCopyCertificates(domain: u32, certificates: *mut *mut NSArray) -> i32;
    fn SecTrustSettingsCopyTrustSettings(certificate: &AnyObject, domain: u32, settings: *mut *mut NSArray<Settings>) -> i32;
    fn SecPolicyCopyProperties(policy: &AnyObject) -> *mut Settings;
    fn SecCertificateCopyData(certificate: &AnyObject) -> *mut NSData;
    fn SecCertificateCopyNormalizedSubjectSequence(certificate: &AnyObject) -> *mut NSData;
    fn SecCertificateCopyNormalizedIssuerSequence(certificate: &AnyObject) -> *mut NSData;
}

fn text(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

fn number(d: &Settings, key: &str) -> Option<i64> {
    d.objectForKey(&text(key))?.downcast::<NSNumber>().ok().map(|n| n.as_i64())
}

fn string(d: &Settings, key: &NSString) -> Option<String> {
    d.objectForKey(key)?.downcast::<NSString>().ok().map(|s| s.to_string())
}

/// Whether trust settings make a certificate a root for TLS with any server. Each entry can be for one purpose,
/// like mail, or for a single server. What counts is what Go makes of them on a Mac, so that Docker's own
/// client and the engine agree.
fn trusted_for_tls(settings: &NSArray<Settings>, self_signed: bool) -> bool {
    let results = settings.iter().filter_map(|s| {
        if let Some(policy) = s.objectForKey(&text("kSecTrustSettingsPolicy")) {
            let policy = unsafe { Retained::from_raw(SecPolicyCopyProperties(&policy)) }?;
            if string(&policy, unsafe { kSecPolicyOid }) != Some(unsafe { kSecPolicyAppleSSL }.to_string()) {
                return None;
            }
        }
        if s.objectForKey(&text("kSecTrustSettingsPolicyString")).is_some() {
            return None;
        }
        Some(number(&s, "kSecTrustSettingsResult").unwrap_or(TRUST_ROOT))
    });
    // No entries at all mean that it's always trusted.
    let result = if settings.is_empty() { Some(TRUST_ROOT) } else { results.into_iter().find(|r| matches!(*r, TRUST_ROOT | TRUST_AS_ROOT | DENY)) };
    result == Some(if self_signed { TRUST_ROOT } else { TRUST_AS_ROOT })
}

fn trust_settings(certificate: &AnyObject, domain: u32) -> Option<Retained<NSArray<Settings>>> {
    let mut settings = std::ptr::null_mut();
    let status = unsafe { SecTrustSettingsCopyTrustSettings(certificate, domain, &mut settings) };
    unsafe { Retained::from_raw(settings) }.filter(|_| status == 0)
}

fn pem(certificate: &NSData) -> String {
    let lines = NSDataBase64EncodingOptions::Encoding64CharacterLineLength | NSDataBase64EncodingOptions::EncodingEndLineWithLineFeed;
    format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", certificate.base64EncodedStringWithOptions(lines))
}

/// The certificates that this Mac's user or an administrator added and trusts for TLS. Apple's own list isn't
/// part of them. None of this makes macOS ask for anything.
pub fn certificates() -> String {
    if let Some(d) = test_folder() {
        return std::fs::read_to_string(d.join("certificates.pem")).unwrap_or_default();
    }
    let mut all = Vec::new();
    for domain in [USER, ADMIN] {
        let mut list = std::ptr::null_mut();
        let status = unsafe { SecTrustSettingsCopyCertificates(domain, &mut list) };
        let Some(list) = unsafe { Retained::from_raw(list) }.filter(|_| status == 0) else { continue };
        for c in list.iter() {
            let data = |copy: unsafe extern "C" fn(&AnyObject) -> *mut NSData| unsafe { Retained::from_raw(copy(&c)) };
            // What the user decided goes before what an administrator did.
            let Some(settings) = trust_settings(&c, USER).or_else(|| trust_settings(&c, ADMIN)) else { continue };
            let self_signed = data(SecCertificateCopyNormalizedSubjectSequence) == data(SecCertificateCopyNormalizedIssuerSequence);
            let Some(pem) = data(SecCertificateCopyData).map(|d| pem(&d)) else { continue };
            if trusted_for_tls(&settings, self_signed) && !all.contains(&pem) {
                all.push(pem);
            }
        }
    }
    all.concat()
}

/// The same, read by a process of its own. It takes macOS 4 MB that this one would never get rid of.
pub async fn read_certificates() -> Option<String> {
    output(std::env::current_exe().ok()?, &["__certificates"]).await
}

// ---- Proxies

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: Option<extern "C" fn(*mut c_void) -> *mut c_void>,
    release: Option<extern "C" fn(*mut c_void)>,
    describe: Option<extern "C" fn(*mut c_void) -> Ref>,
}

type List = NSArray<Settings>;
type OnList = extern "C" fn(*mut c_void, *mut List, Ref);

#[link(name = "CFNetwork", kind = "framework")]
extern "C" {
    static kCFProxyTypeKey: &'static NSString;
    static kCFProxyTypeHTTP: &'static NSString;
    static kCFProxyTypeHTTPS: &'static NSString;
    static kCFProxyTypeSOCKS: &'static NSString;
    static kCFProxyTypeAutoConfigurationURL: &'static NSString;
    static kCFProxyHostNameKey: &'static NSString;
    static kCFProxyPortNumberKey: &'static NSString;
    static kCFProxyAutoConfigurationURLKey: &'static NSString;
    fn CFNetworkCopySystemProxySettings() -> *mut Settings;
    fn CFNetworkCopyProxiesForURL(url: &NSURL, settings: &Settings) -> *mut List;
    fn CFNetworkExecuteProxyAutoConfigurationURL(file: &NSURL, url: &NSURL, done: OnList, context: *const Context) -> Ref;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopAddSource(run_loop: Ref, source: Ref, mode: &NSString);
    fn CFRunLoopRunInMode(mode: &NSString, seconds: f64, after_one: u8) -> i32;
    fn CFRunLoopStop(run_loop: Ref);
    fn CFRunLoopSourceInvalidate(source: Ref);
    fn CFRelease(object: *mut c_void);
}

/// One way to a server, as macOS would go there.
#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    Direct,
    Http(String, u16),
    Socks(String, u16),
}

fn proxy_settings() -> Option<Retained<Settings>> {
    match test_folder() {
        #[allow(deprecated)]
        Some(d) => unsafe { Settings::dictionaryWithContentsOfFile(&text(d.join("proxies.plist").to_str()?)) },
        None => unsafe { Retained::from_raw(CFNetworkCopySystemProxySettings()) },
    }
}

/// Whether macOS sends anything through a proxy.
pub fn proxies_on() -> bool {
    let on = |s: &Settings| ["HTTPEnable", "HTTPSEnable", "SOCKSEnable", "ProxyAutoConfigEnable"].iter().any(|k| number(s, k).unwrap_or(0) != 0);
    autoreleasepool(|_| proxy_settings().is_some_and(|s| on(&s)))
}

/// How macOS would get to a URL, the best way first. Can take a while if a proxy file has to be loaded.
pub fn routes(url: &str) -> Vec<Route> {
    autoreleasepool(|_| proxy_settings().map_or(Vec::new(), |s| routes_by(url, &s)))
}

fn routes_by(url: &str, settings: &Settings) -> Vec<Route> {
    let mut out = Vec::new();
    if let Some(url) = NSURL::URLWithString(&text(url)) {
        // This also knows macOS's rules for what isn't sent through a proxy.
        if let Some(list) = unsafe { Retained::from_raw(CFNetworkCopyProxiesForURL(&url, settings)) } {
            add_routes(&list, &url, &mut out);
        }
    }
    if out.is_empty() {
        out.push(Route::Direct);
    }
    out
}

fn add_routes(list: &List, url: &NSURL, out: &mut Vec<Route>) {
    for p in list.iter() {
        let get = |key: &NSString| string(&p, key);
        let port = p.objectForKey(unsafe { kCFProxyPortNumberKey }).and_then(|n| n.downcast::<NSNumber>().ok()).map_or(0, |n| n.as_u16());
        let host = get(unsafe { kCFProxyHostNameKey }).unwrap_or_default();
        match get(unsafe { kCFProxyTypeKey }) {
            Some(t) if t == unsafe { kCFProxyTypeHTTP }.to_string() || t == unsafe { kCFProxyTypeHTTPS }.to_string() => out.push(Route::Http(host, port)),
            Some(t) if t == unsafe { kCFProxyTypeSOCKS }.to_string() => out.push(Route::Socks(host, port)),
            Some(t) if t == unsafe { kCFProxyTypeAutoConfigurationURL }.to_string() => {
                let file = p.objectForKey(unsafe { kCFProxyAutoConfigurationURLKey }).and_then(|u| u.downcast::<NSURL>().ok());
                // The rest is for when it can't be loaded.
                if let Some(list) = file.and_then(|f| ask_proxy_file(&f, url)) {
                    return add_routes(&list, url, out);
                }
            }
            _ => out.push(Route::Direct),
        }
    }
}

extern "C" fn on_list(found: *mut c_void, list: *mut List, _error: Ref) {
    unsafe {
        *(found as *mut Option<Retained<List>>) = Retained::retain(list);
        CFRunLoopStop(CFRunLoopGetCurrent());
    }
}

/// The proxy file that couldn't be loaded, and when that was.
static UNREACHABLE: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// What couldn't be reached before may be there now.
pub fn network_changed() {
    *UNREACHABLE.lock().unwrap() = None;
}

/// What a company's proxy file says about a URL. macOS runs it, in a process of its own, and keeps it for a while.
fn ask_proxy_file(file: &NSURL, url: &NSURL) -> Option<Retained<List>> {
    // It isn't safe to do this on two threads at once.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // Away from the company its server doesn't answer. That mustn't hold up every connection.
    let name = file.absoluteString()?.to_string();
    if UNREACHABLE.lock().unwrap().as_ref().is_some_and(|(f, at)| *f == name && at.elapsed() < PROXY_FILE_AGAIN) {
        return None;
    }
    let mut found: Option<Retained<List>> = None;
    let context = Context { version: 0, info: (&raw mut found).cast(), retain: None, release: None, describe: None };
    let mode = text("firdock.proxy-file");
    unsafe {
        let source = CFNetworkExecuteProxyAutoConfigurationURL(file, url, on_list, &context);
        if source.is_null() {
            return None;
        }
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, &mode);
        CFRunLoopRunInMode(&mode, PROXY_FILE_SECS, 0);
        CFRunLoopSourceInvalidate(source);
        CFRelease(source.cast_mut());
    }
    if found.is_none() {
        eprintln!("the proxy file {name} can't be loaded, so nothing is sent through a proxy for now");
        *UNREACHABLE.lock().unwrap() = Some((name, Instant::now()));
    }
    found
}

// ---- Changes

/// Posted by securityd when someone changes which certificates are trusted. macOS's own trustd relies on it.
pub const CERTIFICATES_CHANGED: &str = "com.apple.security.certificatetrust";
/// Posted by configd, the first also when another network location or a VPN brings its own proxies.
pub const PROXIES_CHANGED: [&str; 2] = ["com.apple.system.config.proxy_change", "com.apple.system.config.network_change"];

extern "C" {
    fn notify_register_dispatch(name: *const c_char, token: *mut c_int, queue: &DispatchQueue, handler: &Block<dyn Fn(c_int)>) -> u32;
}

/// Is notified whenever macOS posts one of these. In a test it's the folder's name that has to be posted.
pub fn changes(names: &[&str]) -> Arc<Notify> {
    let changed = Arc::new(Notify::new());
    let queue = DispatchQueue::new("firdock.macos", None);
    for name in names {
        let name = test_folder().map_or((*name).into(), |d| d.into_os_string().into_encoded_bytes());
        let (Ok(name), tell) = (CString::new(name), changed.clone()) else { continue };
        let handler = RcBlock::new(move |_: c_int| tell.notify_one());
        let mut token = 0;
        let status = unsafe { notify_register_dispatch(name.as_ptr(), &mut token, &queue, &handler) };
        if status != 0 {
            eprintln!("changes to certificates or proxies on this Mac won't be noticed until Firdock restarts ({status})");
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecPolicyCreateSSL(server: u8, host: Ref) -> *mut AnyObject;
        fn SecPolicyCreateBasicX509() -> *mut AnyObject;
    }

    fn entry(pairs: &[(&str, &AnyObject)]) -> Retained<Settings> {
        let keys: Vec<Retained<NSString>> = pairs.iter().map(|(k, _)| text(k)).collect();
        NSDictionary::from_slices(&keys.iter().map(|k| &**k).collect::<Vec<_>>(), &pairs.iter().map(|(_, v)| *v).collect::<Vec<_>>())
    }

    #[test]
    fn only_roots_for_tls_are_taken() {
        let (tls, mail) = unsafe { (Retained::from_raw(SecPolicyCreateSSL(1, std::ptr::null())).unwrap(), Retained::from_raw(SecPolicyCreateBasicX509()).unwrap()) };
        let (root, as_root, deny, unspecified) = (NSNumber::new_i32(1), NSNumber::new_i32(2), NSNumber::new_i32(3), NSNumber::new_i32(4));
        let host = text("one.corp");
        let (policy, result, only) = ("kSecTrustSettingsPolicy", "kSecTrustSettingsResult", "kSecTrustSettingsPolicyString");
        let trusted = |entries: &[Retained<Settings>], self_signed| trusted_for_tls(&NSArray::from_retained_slice(entries), self_signed);
        assert!(trusted(&[], true), "no entries: always trusted");
        assert!(!trusted(&[], false), "that only makes a root of a self-signed one");
        assert!(trusted(&[entry(&[(policy, &tls)])], true), "without a result it's trusted");
        assert!(trusted(&[entry(&[(policy, &tls), (result, &root)])], true));
        assert!(trusted(&[entry(&[(result, &as_root)])], false), "an intermediate one that was made a root");
        assert!(!trusted(&[entry(&[(policy, &mail), (result, &root)])], true), "trusted for something else");
        assert!(trusted(&[entry(&[(policy, &mail), (result, &deny)]), entry(&[(policy, &tls), (result, &root)])], true));
        assert!(!trusted(&[entry(&[(policy, &tls), (only, &host), (result, &root)])], true), "trusted for one server");
        assert!(!trusted(&[entry(&[(policy, &tls), (result, &deny)])], true));
        assert!(!trusted(&[entry(&[(policy, &tls), (result, &unspecified)])], true));
        assert!(!trusted(&[entry(&[(result, &deny)]), entry(&[(policy, &tls), (result, &root)])], true), "denied for everything");
    }

    #[test]
    fn certificates_become_pem() {
        let p = pem(&NSData::with_bytes(&[0x30; 100]));
        assert!(p.starts_with("-----BEGIN CERTIFICATE-----\nMDAw") && p.ends_with("==\n-----END CERTIFICATE-----\n"));
        assert!(p.lines().all(|l| l.len() <= 64) && p.lines().count() == 5);
    }

    fn settings(plist: &str) -> Retained<Settings> {
        let file = std::env::temp_dir().join(format!("firdock-proxies-{:?}.plist", std::thread::current().id()));
        std::fs::write(&file, format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>{plist}</dict></plist>")).unwrap();
        #[allow(deprecated)]
        let s = unsafe { Settings::dictionaryWithContentsOfFile(&text(file.to_str().unwrap())) }.unwrap();
        std::fs::remove_file(file).unwrap();
        s
    }

    #[test]
    fn routes_are_macos_own() {
        let http = |h: &str, p| Route::Http(h.into(), p);
        let s = settings(
            "<key>HTTPEnable</key><integer>1</integer><key>HTTPProxy</key><string>h.corp</string><key>HTTPPort</key><integer>8080</integer>\
             <key>HTTPSEnable</key><integer>1</integer><key>HTTPSProxy</key><string>127.0.0.1</string><key>HTTPSPort</key><integer>3128</integer>\
             <key>SOCKSEnable</key><integer>1</integer><key>SOCKSProxy</key><string>k.corp</string><key>SOCKSPort</key><integer>1080</integer>\
             <key>ExceptionsList</key><array><string>*.intern.corp</string><string>10.0.0.0/8</string></array>",
        );
        assert_eq!(routes_by("https://registry-1.docker.io:443", &s), [http("127.0.0.1", 3128), Route::Socks("k.corp".into(), 1080)]);
        assert_eq!(routes_by("http://deb.debian.org:80", &s)[0], http("h.corp", 8080));
        for exception in ["https://registry.intern.corp:5000", "https://10.1.2.3:443", "https://localhost:5000"] {
            assert_eq!(routes_by(exception, &s), [Route::Direct], "{exception}");
        }
        assert_eq!(routes_by("not a URL", &s), [Route::Direct]);
        assert_eq!(routes_by("https://a.com", &settings("")), [Route::Direct]);
    }

    #[test]
    fn proxy_files_are_run() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let mut ask = [0; 2048];
                let n = c.read(&mut ask).unwrap_or(0);
                if ask[..n].starts_with(b"GET ") {
                    let js = "function FindProxyForURL(u, h) { return h == 'a.com' ? 'PROXY p.corp:3128; SOCKS k.corp:1080; DIRECT' : 'DIRECT'; }";
                    let _ = c.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/x-ns-proxy-autoconfig\r\nContent-Length: {}\r\n\r\n{js}", js.len()).as_bytes());
                }
            }
        });
        let s = settings(&format!("<key>ProxyAutoConfigEnable</key><integer>1</integer><key>ProxyAutoConfigURLString</key><string>http://127.0.0.1:{port}/proxy.pac</string>"));
        assert_eq!(routes_by("https://a.com:443", &s), [Route::Http("p.corp".into(), 3128), Route::Socks("k.corp".into(), 1080), Route::Direct]);
        assert_eq!(routes_by("https://b.com:443", &s), [Route::Direct]);
        // A server that takes connections and never answers only holds up the first who asks.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let silent = settings(&format!("<key>ProxyAutoConfigEnable</key><integer>1</integer><key>ProxyAutoConfigURLString</key><string>http://127.0.0.1:{port}/proxy.pac</string>"));
        let begin = Instant::now();
        assert!((0..20).all(|_| routes_by("https://a.com:443", &silent) == [Route::Direct]));
        assert!(begin.elapsed() < 2 * Duration::from_secs_f64(PROXY_FILE_SECS));
    }

    #[tokio::test]
    async fn changes_are_heard_of() {
        extern "C" {
            fn notify_post(name: *const c_char) -> u32;
        }
        let name = format!("dev.firdock.test.{}", std::process::id());
        let changed = changes(&["dev.firdock.test.other", &name]);
        let posted = CString::new(test_folder().map_or(name.into(), |d| d.into_os_string().into_encoded_bytes())).unwrap();
        // Several at once are one.
        for _ in 0..3 {
            unsafe { notify_post(posted.as_ptr()) };
        }
        tokio::time::timeout(PATIENCE, changed.notified()).await.unwrap();
    }

    #[test]
    fn ssh_settings_name_an_agent() {
        let agent = |line: &str| identity_agent(&format!("user me\n{line}\nport 22\n"));
        assert_eq!(agent("identityagent /Users/me/Library/Group Containers/x/t/agent.sock").as_deref(), Some("/Users/me/Library/Group Containers/x/t/agent.sock"));
        assert_eq!(agent("identityagent SSH_AUTH_SOCK"), None);
        assert_eq!(agent("identityagent none"), None);
        assert_eq!(agent("identityagent $HOME"), std::env::var("HOME").ok());
        assert_eq!(agent("identityagent ${HOME}"), std::env::var("HOME").ok());
        assert_eq!(agent("forwardagent no"), None);
    }
}
