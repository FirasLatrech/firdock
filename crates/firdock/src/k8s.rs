// `firdock k8s`: the cluster in the VM, and how kubectl on the Mac finds it.
use crate::kubeconfig::{self, Entry};
use crate::machine::{call, run_there, shared_cwd};
use crate::{channel, Paths};
use serde_json::{json, Value};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::time::{Duration, Instant};

const PORT_WAIT: Duration = Duration::from_secs(1);
const USAGE: &str = "Usage: firdock k8s <command>

  start                 Create the cluster, or start it again
  stop                  Stop it. Everything in it is kept
  delete                Delete it with everything in it, volumes too
  status                Show whether it runs, and which ports it has on this Mac
  kubeconfig            Print the path of its kubeconfig
  kubeconfig --merge    Add it to your own kubeconfig as a context. The current one stays
  kubeconfig --unmerge  Take it out again
";

fn folder(p: &Paths) -> String {
    format!("{}/k8s", p.home)
}

fn file(p: &Paths) -> String {
    format!("{}/kubeconfig", folder(p))
}

fn server() -> String {
    format!("https://127.0.0.1:{}", channel::k8s_port())
}

fn entry(p: &Paths) -> Entry {
    Entry { name: channel::context().into(), server: server(), keys: folder(p) }
}

/// Keeps the keys to the cluster, for this user only.
fn save(p: &Paths, keys: &Value) -> std::io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder(p))?;
    let write = |name: &str, text: &str| {
        let path = format!("{}/{name}", folder(p));
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        std::io::Write::write_all(&mut f, text.as_bytes())
    };
    for (name, key) in [("ca.crt", "ca"), ("client.crt", "cert"), ("client.key", "key")] {
        write(name, keys[key].as_str().unwrap_or(""))?;
    }
    write("kubeconfig", &entry(p).alone())
}

fn state(p: &Paths) -> Option<Value> {
    serde_json::from_str(&crate::ask(p, "state")?).ok()
}

// The daemon opens the port when it hears that there's a cluster.
fn reachable(p: &Paths) -> bool {
    let begin = Instant::now();
    while begin.elapsed() < PORT_WAIT {
        if state(p).is_some_and(|s| s["k8s_port"] == true) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn start(p: &Paths) -> Result<(), String> {
    let begin = Instant::now();
    if crate::ask(p, "status").is_none() {
        crate::start(p)?;
    }
    let keys = call(p, json!({"op": "k8s", "do": "start"}))?;
    save(p, &keys).map_err(|e| format!("{}: {e}", folder(p)))?;
    println!("Kubernetes {} is ready after {:.1}s.", keys["version"].as_str().unwrap_or(""), begin.elapsed().as_secs_f32());
    if !reachable(p) {
        eprintln!("Another program on this Mac uses port {}, so kubectl can't reach the cluster until that ends.", channel::k8s_port());
    }
    println!("Use it with: firdock kubectl get pods");
    println!("Or with your own kubectl and other tools: firdock k8s kubeconfig --merge");
    Ok(())
}

fn delete(p: &Paths) -> Result<(), String> {
    call(p, json!({"op": "k8s", "do": "delete"}))?;
    let _ = std::fs::remove_dir_all(folder(p));
    println!("Deleted.");
    Ok(())
}

fn merge(p: &Paths, add: bool) -> Result<(), String> {
    let theirs = kubeconfig::users_file().ok_or("HOME isn't set")?;
    let name = channel::context();
    if add && !std::path::Path::new(&file(p)).exists() {
        return Err("there's no cluster yet. Create it with: firdock k8s start".into());
    }
    let ours = entry(p);
    let changed = kubeconfig::edit(&theirs, |text| if add { kubeconfig::add(text, &ours) } else { kubeconfig::remove(text, &ours) })
        .map_err(|e| format!("{} was left as it is: {e}.\nYou can use the cluster without changing it: export KUBECONFIG={}", theirs.display(), file(p)))?;
    match (add, changed) {
        (true, true) => println!("Added the context `{name}` to {}.", theirs.display()),
        (true, false) => println!("The context `{name}` is in {} already.", theirs.display()),
        (false, true) => println!("Took the context `{name}` out of {}.", theirs.display()),
        (false, false) => println!("There's no context `{name}` in {}.", theirs.display()),
    }
    if add {
        println!("Use it with: kubectl --context {name} get pods");
        println!("Your current context was not changed. To change it: kubectl config use-context {name}");
    }
    Ok(())
}

/// Takes the cluster out of the user's own kubeconfig if it's in there, for `firdock uninstall`.
pub fn forget(p: &Paths) {
    let Some(theirs) = kubeconfig::users_file() else { return };
    if kubeconfig::edit(&theirs, |text| kubeconfig::remove(text, &entry(p))) == Ok(true) {
        println!("Took the context `{}` out of {}.", channel::context(), theirs.display());
    }
}

fn status(p: &Paths) -> Result<(), String> {
    let Some(state) = state(p) else {
        println!("off (Firdock isn't running)");
        return Ok(());
    };
    // Asking the VM would wake it up.
    if state["asleep"] == true {
        println!("{}", if state["k8s"].is_object() { "asleep (starts by itself when it's used)" } else { "off" });
        return Ok(());
    }
    let s = call(p, json!({"op": "k8s", "do": "status"}))?;
    match s["state"].as_str().unwrap_or("") {
        "asleep" => println!("asleep (starts by itself when it's used)"),
        word => println!("{word}"),
    }
    if let Some(v) = s["version"].as_str() {
        println!("version     {v}");
    }
    if let Some(v) = s["newer"].as_str() {
        println!("            {v} comes with: firdock k8s start");
    }
    if s["state"] == "running" {
        println!("pods        {}", s["pods"]);
        println!("memory      {} MB, without the pods", s["memory"].as_u64().unwrap_or(0) >> 20);
        println!("API         {}", server());
        println!("kubeconfig  {}", file(p));
        for l in state["k8s"]["ports"].as_array().into_iter().flatten() {
            println!("port        localhost:{}/{} -> {}", l["port"], l["proto"].as_str().unwrap_or(""), l["to"].as_str().unwrap_or(""));
        }
    }
    Ok(())
}

/// kubectl as k3s brings it along, for Macs that have none.
pub fn kubectl(p: &Paths, args: &[String]) -> Result<i32, String> {
    if args.iter().find(|a| !a.starts_with('-')).is_some_and(|a| a == "port-forward") {
        return Err("port-forward needs a kubectl on this Mac, because this one runs in the VM.\nA service of type LoadBalancer is on localhost without it.".into());
    }
    run_there(p, json!({"op": "kubectl", "cwd": shared_cwd(), "argv": args}))
}

pub fn command(p: &Paths, args: &[String]) -> Result<(), String> {
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["start"] => start(p),
        ["stop"] => call(p, json!({"op": "k8s", "do": "stop"})).map(|_| println!("Stopped.")),
        ["delete"] => delete(p),
        ["status"] => status(p),
        ["kubeconfig"] => {
            println!("{}", file(p));
            Ok(())
        }
        ["kubeconfig", "--merge"] => merge(p, true),
        ["kubeconfig", "--unmerge"] => merge(p, false),
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    }
}
