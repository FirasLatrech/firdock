//! Kubernetes: what it is and a button to start it while it's off, then its pods and services by namespace, and the page
//! of one of them. The cluster is followed only while it's on the screen.
use super::kit::{bar, notice, Ask};
use super::*;
use crate::cluster::{self, Condition, Event, Follow, Health, Known, Pod, Service};
use crate::menu::Item;

/// How long an empty cluster is followed after the last news. The VM can't sleep meanwhile.
const LINGER: Duration = Duration::from_secs(10);
/// The ages are in minutes.
const TICK: Duration = Duration::from_secs(60);
/// Longer than a window on the screen takes to draw.
const DRAWN: Duration = Duration::from_secs(2);
/// Namespaces nobody made, which come last.
const SYSTEM: &str = "kube-";

/// What happened to the pod on the right.
struct Events {
    uid: String,
    /// Nothing new comes without this.
    follow: Option<Follow>,
    list: Option<Vec<Event>>,
}

#[derive(Default)]
pub(super) struct Cluster {
    known: Known,
    /// It's being started, stopped or deleted, and how far that is.
    doing: Option<String>,
    error: Option<String>,
    /// None until they're known.
    pods: Option<Vec<Pod>>,
    services: Option<Vec<Service>>,
    pub(super) selected: Option<String>,
    /// Pods and services are followed for as long as this is held.
    follow: Option<[Follow; 2]>,
    events: Option<Events>,
    turn: u64,
    /// Why following ended.
    trouble: Option<String>,
    /// Nothing runs in it, so it isn't followed until something happens in the VM.
    resting: bool,
    /// Someone has asked for it while the VM was asleep.
    waking: bool,
    /// The window has drawn itself since the last tick.
    drawn: bool,
    ticking: bool,
    shared: bool,
}

enum Heard {
    Pods(Result<Vec<Pod>, String>),
    Services(Result<Vec<Service>, String>),
}

/// "pod/default/web" → its kind, namespace and name.
fn split(key: &str) -> (&str, &str, &str) {
    let mut p = key.splitn(3, '/');
    (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""))
}

fn pod_key(p: &Pod) -> String {
    format!("pod/{}/{}", p.space, p.name)
}

fn service_key(s: &Service) -> String {
    format!("service/{}/{}", s.space, s.name)
}

fn space_key(space: &str) -> String {
    format!("namespace/{space}")
}

fn color(h: Health) -> Rgba {
    match h {
        Health::Good => green(),
        Health::Busy => amber(),
        Health::Bad => red(),
        Health::Over => faint(),
    }
}

/// Whether a row is under its namespace.
pub(super) fn is_inside(key: &str) -> bool {
    !key.starts_with("namespace/")
}

/// "http://localhost:8080", for what a browser may open.
fn link(p: &cluster::Port) -> Option<String> {
    let here = p.here.filter(|_| p.proto == "tcp")?;
    Some(format!("{}://localhost:{here}", if matches!(p.port, 443 | 8443) { "https" } else { "http" }))
}

impl Cluster {
    pub(super) fn with(selected: Option<String>) -> Cluster {
        Cluster { selected, ..Default::default() }
    }

    /// Whether there's a list to show, or only words about the whole.
    pub(super) fn has_list(&self) -> bool {
        self.known.on && self.doing.is_none() && self.trouble.is_none() && !self.all().is_empty()
    }

    fn pods(&self) -> &[Pod] {
        self.pods.as_deref().unwrap_or_default()
    }

    fn services(&self) -> &[Service] {
        self.services.as_deref().unwrap_or_default()
    }

    fn pod(&self, key: &str) -> Option<&Pod> {
        self.pods().iter().find(|p| pod_key(p) == key)
    }

    fn service(&self, key: &str) -> Option<&Service> {
        self.services().iter().find(|s| service_key(s) == key)
    }

    /// Every namespace with something in it: `default` first, and those of Kubernetes itself last.
    fn spaces(&self) -> Vec<&str> {
        let mut all: Vec<&str> = self.pods().iter().map(|p| p.space.as_str()).chain(self.services().iter().map(|s| s.space.as_str())).collect();
        all.sort_by_key(|s| (s.starts_with(SYSTEM), *s != "default", *s));
        all.dedup();
        all
    }

    fn all(&self) -> Vec<String> {
        self.pods().iter().map(pod_key).chain(self.services().iter().map(service_key)).collect()
    }

    /// Everything that can be found by its name: the key, the name and how it is.
    pub(super) fn names(&self) -> Vec<(String, String, String)> {
        let pods = self.pods().iter().map(|p| (pod_key(p), p.name.clone(), format!("pod · {}", p.condition.says.to_lowercase())));
        pods.chain(self.services().iter().map(|s| (service_key(s), s.name.clone(), "service".into()))).collect()
    }

    pub(super) fn is_on(&self) -> bool {
        self.known.on
    }

    /// Whether anything in it runs, or will. An empty one is all the VM needs to fall asleep.
    fn is_idle(&self) -> bool {
        self.pods().iter().all(|p| p.condition.health == Health::Over)
    }

    /// Ends every kubectl. What's known so far stays.
    fn let_go(&mut self) {
        self.follow = None;
        if let Some(e) = self.events.as_mut() {
            e.follow = None;
        }
    }

    pub(super) fn select(&mut self, key: &str) {
        self.selected = Some(key.to_string());
        // Someone is looking, so it's followed for a while once more.
        self.resting = false;
    }

    fn forget(&mut self) {
        (self.follow, self.events, self.pods, self.services, self.trouble) = (None, None, None, None, None);
        self.resting = false;
    }

    /// Where a service answers on the Mac: each port that leads there, with what a browser would open.
    fn doors<'a>(&'a self, s: &'a Service) -> impl Iterator<Item = &'a cluster::Port> {
        s.ports.iter().filter(|p| s.has(p, &self.known.ports))
    }
}

impl Root {
    /// What the daemon says about the cluster, each time something has changed.
    pub(super) fn take_cluster(&mut self, known: Known, cx: &mut Context<Self>) {
        let c = &mut self.cluster;
        // Whatever happened may be a new pod.
        if known.mark != c.known.mark {
            c.resting = false;
        }
        if known == c.known {
            return;
        }
        if !known.on {
            c.forget();
        }
        c.known = known;
        if self.section == Section::Kubernetes {
            cx.notify();
        }
    }

    /// Nothing is followed while something else is on the screen.
    pub(super) fn leave_cluster(&mut self) {
        let c = &mut self.cluster;
        c.waking &= self.asleep && self.section == Section::Kubernetes;
        if self.section != Section::Kubernetes || self.engine != Engine::Running || self.asleep && !c.waking {
            c.let_go();
            c.trouble = None;
        }
    }

    /// Follows the pods and services for as long as they're drawn. Only with `wake` does this start the VM.
    fn follow_cluster(&mut self, wake: bool, cx: &mut Context<Self>) {
        let c = &mut self.cluster;
        c.drawn = true;
        if c.follow.is_some() || c.resting || !c.known.on || c.doing.is_some() || !wake && (self.asleep || c.trouble.is_some()) {
            return;
        }
        c.trouble = None;
        c.waking = wake;
        c.turn += 1;
        let turn = c.turn;
        c.shared = cluster::is_shared();
        let (tx, mut rx) = unbounded();
        let (pods, services) = (tx.clone(), tx);
        c.follow = Some([
            cluster::follow("/api/v1/pods", cluster::pod, move |r| pods.unbounded_send(Heard::Pods(r)).is_ok()),
            cluster::follow("/api/v1/services", cluster::service, move |r| services.unbounded_send(Heard::Services(r)).is_ok()),
        ]);
        cx.spawn(async move |this, cx| {
            while let Some(news) = rx.next().await {
                if !this.update(cx, |t, cx| t.cluster.turn == turn && t.cluster.follow.is_some() && t.hear_cluster(news, cx)).unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
        self.tick_cluster(cx);
    }

    fn hear_cluster(&mut self, news: Heard, cx: &mut Context<Self>) -> bool {
        let c = &mut self.cluster;
        let trouble = match news {
            Heard::Pods(Ok(l)) => {
                c.pods = Some(l);
                None
            }
            Heard::Services(Ok(l)) => {
                c.services = Some(l);
                None
            }
            Heard::Pods(Err(e)) | Heard::Services(Err(e)) => Some(e),
        };
        if let Some(e) = trouble {
            c.follow = None;
            c.trouble = Some(e);
            cx.notify();
            return false;
        }
        // The page of a pod that's gone has nothing more to say.
        if c.pods.is_some() && c.services.is_some() && c.selected.as_ref().is_some_and(|k| is_inside(k) && c.pod(k).is_none() && c.service(k).is_none()) {
            c.selected = None;
        }
        if c.pods.is_some() && c.services.is_some() && c.is_idle() {
            self.rest_soon(cx);
        }
        cx.notify();
        true
    }

    /// Lets go of a cluster in which nothing runs, so that the VM can fall asleep.
    fn rest_soon(&mut self, cx: &mut Context<Self>) {
        let turn = self.cluster.turn;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LINGER).await;
            let _ = this.update(cx, |t, _| {
                let c = &mut t.cluster;
                if c.turn == turn && c.is_idle() && c.follow.is_some() {
                    c.let_go();
                    c.resting = true;
                }
            });
        })
        .detach();
    }

    /// Once a minute the ages move on. A window that doesn't draw that is covered, and then nothing is followed until it's
    /// back: it has something left to draw then.
    fn tick_cluster(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.cluster.ticking, true) {
            return;
        }
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            let _ = this.update(cx, |t, cx| {
                t.cluster.drawn = false;
                cx.notify();
            });
            cx.background_executor().timer(DRAWN).await;
            let go_on = this.update(cx, |t, _| {
                let c = &mut t.cluster;
                if !c.drawn {
                    c.let_go();
                }
                c.ticking = c.follow.is_some();
                c.ticking
            });
            if !go_on.unwrap_or(false) {
                return;
            }
        })
        .detach();
    }

    /// Follows what happens to the pod on the right.
    fn follow_events(&mut self, p: &Pod, cx: &mut Context<Self>) {
        if self.cluster.follow.is_none() || self.walking || self.cluster.events.as_ref().is_some_and(|e| e.uid == p.uid && e.follow.is_some()) {
            return;
        }
        let (tx, mut rx) = unbounded();
        let follow = cluster::follow(&cluster::events_of(p), cluster::event, move |r| tx.unbounded_send(r).is_ok());
        let known = self.cluster.events.take().filter(|e| e.uid == p.uid).and_then(|e| e.list);
        self.cluster.events = Some(Events { uid: p.uid.clone(), follow: Some(follow), list: known });
        let uid = p.uid.clone();
        cx.spawn(async move |this, cx| {
            while let Some(Ok(mut list)) = rx.next().await {
                // They come in the order they first happened in, and many happen within one second.
                list.reverse();
                list.sort_by_key(|e| std::cmp::Reverse(e.last));
                let go_on = this.update(cx, |t, cx| {
                    let Some(e) = t.cluster.events.as_mut().filter(|e| e.uid == uid) else { return false };
                    e.list = Some(list);
                    cx.notify();
                    true
                });
                if !go_on.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Starts, stops or deletes the cluster, and shows how far that is.
    pub(super) fn change_cluster(&mut self, what: &'static str, cx: &mut Context<Self>) {
        if self.cluster.doing.is_some() {
            return;
        }
        let first = match what {
            "start" => "Starting",
            "stop" => "Stopping",
            _ => "Deleting",
        };
        self.cluster.forget();
        (self.cluster.doing, self.cluster.error) = (Some(first.into()), None);
        cx.notify();
        let (tx, mut rx) = unbounded::<String>();
        cx.spawn(async move |this, cx| {
            while let Some(step) = rx.next().await {
                let _ = this.update(cx, |t, cx| {
                    if t.cluster.doing.is_some() {
                        t.cluster.doing = Some(step);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        let shared = what == "delete" && cluster::is_shared();
        cx.spawn(async move |this, cx| {
            let (r, known) = cx
                .background_spawn(async move {
                    // Its entry in the user's kubeconfig leads to keys that go with it.
                    let r = if shared { cluster::share(false) } else { Ok(()) };
                    let r = r.and_then(|_| cluster::change(what, |step| drop(tx.unbounded_send(step.to_string()))));
                    (r, cluster::look())
                })
                .await;
            let _ = this.update(cx, |t, cx| {
                t.cluster.doing = None;
                // Someone may be doing something else meanwhile.
                if t.section != Section::Kubernetes {
                    match &r {
                        Ok(()) if what == "start" => t.show_info("Kubernetes is running".into(), cx),
                        Ok(()) => {}
                        Err(e) => t.show_error(e.clone(), cx),
                    }
                }
                t.cluster.error = r.err();
                t.cluster.selected = t.cluster.selected.take().filter(|_| what != "delete");
                t.take_cluster(known, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Adds the cluster to the user's own kubectl, or takes it out again.
    fn share_cluster(&mut self, on: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { cluster::share(on) }).await;
            let _ = this.update(cx, |t, cx| {
                t.cluster.shared = cluster::is_shared();
                match r {
                    Ok(()) if on => t.show_info(format!("Use it with kubectl --context {}. Your current context hasn't changed.", crate::channel::context()), cx),
                    Ok(()) => t.show_info("Your kubectl is as it was before".into(), cx),
                    Err(e) => t.show_error(e, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Names what goes with the cluster, and asks.
    fn ask_delete_cluster(&mut self, cx: &mut Context<Self>) {
        let (c, awake) = (&self.cluster, self.cluster.known.on && !self.asleep);
        let names = |all: Vec<String>| if all.len() > 8 { all[..7].iter().cloned().chain([format!("and {} more", all.len() - 7)]).collect() } else { all };
        let pods = names(c.pods().iter().map(|p| p.name.clone()).collect());
        let services = names(c.services().iter().map(|s| s.name.clone()).collect());
        let shared = cluster::is_shared();
        cx.spawn(async move |this, cx| {
            // Volumes hold what can't be made again, so they're asked for by name.
            let volumes = if awake { cx.background_spawn(async { cluster::volumes() }).await.ok() } else { None };
            let _ = this.update(cx, |t, cx| {
                let known = volumes.is_some();
                let volumes = names(volumes.unwrap_or_default());
                let nothing = known && pods.is_empty() && services.is_empty() && volumes.is_empty();
                let what = if nothing {
                    "Nothing is in it."
                } else if known {
                    "Everything in it is deleted for good."
                } else {
                    "All pods, services and volumes in it are deleted for good, with their data."
                };
                let words = format!("{what} Docker's images stay.{}", if shared { " It's taken out of your own kubectl as well." } else { "" });
                let lists = [("Pods", pods, false), ("Services", services, false), ("Volumes, with their data", volumes, true)];
                t.ask(
                    Ask {
                        title: "Delete the cluster?".into(),
                        words,
                        lists: lists.into_iter().filter(|l| !l.1.is_empty()).map(|(head, all, data)| (head.to_string(), all, data)).collect(),
                        extra: None,
                        go: "Delete cluster".into(),
                        go_extra: None,
                        act: Rc::new(|t, _, _, cx| t.change_cluster("delete", cx)),
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    pub(super) fn ask_delete_pod(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(p) = self.cluster.pod(key) else {
            // What else is in the list belongs to whoever wrote it down in a file.
            return if is_inside(key) { self.show_info("Services are deleted with kubectl".into(), cx) };
        };
        let body = match &p.owner {
            Some(o) if !o.starts_with("job ") => format!("The {o} makes a new one right away. To get rid of it for good, delete that with kubectl."),
            _ => "Nothing makes a new one. What it has written outside a volume is gone.".into(),
        };
        self.confirm = Some(Confirm { title: format!("Delete the pod {}?", p.name), body, action: Action::DeletePod(key.to_string()) });
        cx.notify();
    }

    pub(super) fn delete_pod(&mut self, key: &str, cx: &mut Context<Self>) {
        let (_, space, name) = split(key);
        let (space, name) = (space.to_string(), name.to_string());
        cx.spawn(async move |this, cx| {
            if let Err(e) = cx.background_spawn(async move { cluster::delete_pod(&space, &name) }).await {
                let _ = this.update(cx, |t, cx| t.show_error(e, cx));
            }
        })
        .detach();
    }

    /// The button over the list, with what can be done with the whole cluster.
    pub(super) fn cluster_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.cluster.known.made && !self.cluster.known.on || self.cluster.doing.is_some() {
            return None;
        }
        let root = cx.entity();
        Some(menu::button(icon_button("cluster-more", "more", 14., "More"), move |_, cx| root.update(cx, |t, cx| t.cluster_items(cx))).into_any_element())
    }

    fn cluster_items(&mut self, cx: &mut Context<Self>) -> Vec<Item> {
        self.cluster.shared = cluster::is_shared();
        let (on, shared) = (self.cluster.known.on, self.cluster.shared);
        let label = if shared { "Take out of my kubectl" } else { "Add to my kubectl" };
        let run = if on { "Stop" } else { "Start" };
        vec![
            Item::new(label).icon("shell").on_click(cx.listener(move |t, _, _, cx| t.share_cluster(!shared, cx))),
            Item::separator(),
            Item::new(run).icon(if on { "stop" } else { "play" }).on_click(cx.listener(move |t, _, _, cx| t.change_cluster(if on { "stop" } else { "start" }, cx))),
            Item::new("Delete cluster…").icon("delete").danger().on_click(cx.listener(|t, _, _, cx| t.ask_delete_cluster(cx))),
        ]
    }

    pub(super) fn cluster_rows(&self) -> Vec<Row> {
        let c = &self.cluster;
        let mut rows = Vec::new();
        for space in c.spaces() {
            let named = self.matches(space);
            let pods = c.pods().iter().filter(|p| p.space == space && (named || self.matches(&p.name) || self.matches(&p.condition.says))).map(pod_key);
            let services = c.services().iter().filter(|s| s.space == space && (named || self.matches(&s.name))).map(service_key);
            let inside: Vec<Row> = pods.chain(services).map(Row::Kube).collect();
            if inside.is_empty() {
                continue;
            }
            let head = space_key(space);
            let folded = self.collapsed.contains(&head) && self.search.is_empty();
            rows.push(Row::Kube(head));
            if !folded {
                rows.extend(inside);
            }
        }
        rows
    }

    /// Left and right in the list fold a namespace, or go up to it. False when the key means nothing here.
    pub(super) fn fold_space(&mut self, key: &str, right: bool, cx: &mut Context<Self>) -> bool {
        if !is_inside(key) {
            self.fold(key, !right, cx);
        } else if !right {
            self.pick(&Row::Kube(space_key(split(key).1)), cx);
        } else {
            return false;
        }
        true
    }

    pub(super) fn cluster_face(&mut self, key: &str, group: &SharedString, cx: &mut Context<Self>) -> Option<rows::Face> {
        let (kind, space, _) = split(key);
        Some(match kind {
            "pod" => {
                let p = self.cluster.pod(key)?;
                let image = p.parts.iter().find(|p| !p.first).map_or("", |p| p.image.as_str());
                let restarts = (p.restarts > 0).then(|| plural(p.restarts as usize, "restart"));
                let age = p.created.map(|c| cluster::age(c, cluster::now()));
                rows::Face {
                    badge: container_avatar(image, self.logos.get(image).copied().flatten(), color(p.condition.health)).into_any_element(),
                    title: p.name.clone(),
                    sub: [Some(p.condition.says.clone()), restarts, age].into_iter().flatten().collect::<Vec<_>>().join(" · "),
                    tint: (p.condition.health == Health::Bad).then(red),
                    actions: vec![self.delete_action(&Row::Kube(key.to_string()), "Delete pod", group, cx)],
                }
            }
            "service" => {
                let s = self.cluster.service(key)?;
                let doors: Vec<&cluster::Port> = self.cluster.doors(s).collect();
                let places: Vec<String> = doors.iter().filter_map(|p| p.here).map(|p| format!("localhost:{p}")).collect();
                let sub = match (&places[..], &s.outside) {
                    ([], Some(o)) => format!("Leads to {o}"),
                    ([], _) => "Only inside the cluster".into(),
                    ([one], _) => one.clone(),
                    ([one, rest @ ..], _) => format!("{one} and {} more", rest.len()),
                };
                let open = doors.iter().find_map(|p| link(p));
                rows::Face {
                    badge: avatar(&s.name, "network", None, None, 30.).into_any_element(),
                    title: s.name.clone(),
                    sub,
                    tint: None,
                    actions: open
                        .map(|url| {
                            row_action(format!("web-{key}"), "globe", "Open in browser", group)
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    data::open_url(&url);
                                })
                                .into_any_element()
                        })
                        .into_iter()
                        .collect(),
                }
            }
            _ => {
                let pods: Vec<&Pod> = self.cluster.pods().iter().filter(|p| p.space == space).collect();
                let failing = pods.iter().filter(|p| p.condition.health == Health::Bad).count();
                let services = self.cluster.services().iter().filter(|s| s.space == space).count();
                let count = |n: usize, what: &str| (n > 0).then(|| plural(n, what));
                rows::Face {
                    badge: stack_icon().into_any_element(),
                    title: space.to_string(),
                    sub: [count(pods.len(), "pod"), count(services, "service"), (failing > 0).then(|| format!("{failing} failing"))].into_iter().flatten().collect::<Vec<_>>().join(" · "),
                    tint: (failing > 0).then(red),
                    actions: Vec::new(),
                }
            }
        })
    }

    /// What a right click on a row offers.
    pub(super) fn cluster_menu(&mut self, key: &str, cx: &mut Context<Self>) -> Vec<Item> {
        let (kind, space, name) = split(key);
        let copy = |label: &str, what: String, cx: &mut Context<Self>| Item::new(label.to_string()).icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(what.clone(), cx)));
        match kind {
            "pod" => {
                let gone = key.to_string();
                vec![
                    copy("Copy name", name.into(), cx),
                    copy("Copy a command for its shell", format!("{} kubectl exec -it -n {space} {name} -- sh", crate::channel::context()), cx),
                    Item::separator(),
                    Item::new("Delete…").icon("delete").danger().keys_of(commands::Delete).on_click(cx.listener(move |t, _, _, cx| t.ask_delete_pod(&gone, cx))),
                ]
            }
            "service" => {
                let url = self.cluster.service(key).and_then(|s| self.cluster.doors(s).find_map(link));
                let open = url.clone();
                let domain = self.cluster.service(key).map(Service::domain).unwrap_or_default();
                vec![
                    Item::new("Open in browser").icon("globe").keys_of(commands::OpenInBrowser).on_click(move |_, _, _| data::open_url(open.as_deref().unwrap_or_default())).enabled(url.is_some()),
                    Item::separator(),
                    copy("Copy name", name.into(), cx),
                    copy("Copy address in the cluster", domain, cx),
                ]
            }
            _ => vec![copy("Copy name", space.into(), cx)],
        }
    }

    /// What ⌘O opens, if a service is on the right that answers on the Mac.
    pub(super) fn cluster_door(&self) -> Option<String> {
        let s = self.cluster.service(self.cluster.selected.as_ref()?).filter(|_| self.section == Section::Kubernetes)?;
        self.cluster.doors(s).find_map(link)
    }

    pub(super) fn is_pod(&self, key: &str) -> bool {
        self.cluster.pod(key).is_some()
    }

    /// The list on the left. It's only there if there's something in it.
    pub(super) fn render_cluster(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        self.follow_cluster(false, cx);
        self.load_cluster_logos(cx);
        self.render_rows(window, cx)
    }

    /// The pictures of the images that pods use, like those of containers.
    fn load_cluster_logos(&mut self, cx: &mut Context<Self>) {
        let new: HashSet<String> = self.cluster.pods().iter().flat_map(|p| &p.parts).map(|p| p.image.clone()).filter(|i| !self.logos.contains_key(i)).collect();
        if new.is_empty() {
            return;
        }
        self.logos.extend(new.iter().map(|i| (i.clone(), None)));
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { new.into_iter().filter_map(|i| Some((data::image_logo(&i, false)?, i))).collect::<Vec<_>>() }).await;
            let _ = this.update(cx, |t, cx| {
                t.logos.extend(found.into_iter().map(|(l, i)| (i, l)));
                cx.notify();
            });
        })
        .detach();
    }

    /// The page on the right, or all of it while there's no list.
    pub(super) fn render_cluster_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.cluster.has_list() {
            let key = self.cluster.selected.clone().unwrap_or_default();
            if let Some(p) = self.cluster.pod(&key).cloned() {
                return self.render_pod(p, window, cx);
            }
            if let Some(s) = self.cluster.service(&key).cloned() {
                return self.render_service(s, cx);
            }
            return empty_state("wheel", "Nothing selected", "Select a pod to see its log and why it doesn't start, or a service to see where it answers.").into_any_element();
        }
        self.follow_cluster(false, cx);
        let bar = top_bar().child(pane_title("Kubernetes".into())).children(self.cluster_button(cx));
        let body = self.cluster_state(cx);
        div().flex().flex_col().flex_1().min_w_0().h_full().child(bar).child(body).into_any_element()
    }

    /// How the cluster is while there's nothing in it to show.
    fn cluster_state(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let c = &self.cluster;
        let start = |label: &str, cx: &mut Context<Self>| button("cluster-start", label, true).on_click(cx.listener(|t, _, _, cx| t.change_cluster("start", cx)));
        if let Some(step) = c.doing.clone() {
            let hint = if step.starts_with("Downloading") { "It's downloaded once, into the VM. You can use the app meanwhile." } else { "" };
            return empty_state("wheel", &format!("{step}…"), hint).child(div().mt_3().w(px(220.)).child(bar(None, accent(), 3.))).into_any_element();
        }
        if !c.known.on {
            let (title, hint, label) = match c.known.made {
                true => ("Kubernetes is stopped", "Everything in the cluster is kept.", "Start"),
                false => ("Kubernetes", "A cluster of your own in Firdock, to try out what will run on a real one. Images you've built are there without a registry, and services answer on localhost.", "Start Kubernetes"),
            };
            let costs = (!c.known.made).then(|| div().mt_1().text_xs().text_color(muted()).max_w(px(280.)).child("The first start downloads 85 MB. While it runs it uses about 200 MB of memory, and nothing when it's off."));
            let error = c.error.clone().map(|e| {
                let said = explain(&e);
                div().mt_3().w(px(360.)).text_left().child(notice("alert", red(), "Kubernetes didn't start", said.short))
            });
            return empty_state("wheel", title, hint).children(costs).child(div().mt_3().child(start(label, cx))).children(error).into_any_element();
        }
        if let Some(why) = c.trouble.clone() {
            let said = explain(&why);
            let short = if why.is_empty() { "The connection to the VM ended." } else { &said.short };
            return self.trouble("Couldn't load the cluster", short, said.details, |t, cx| t.follow_cluster(true, cx), cx);
        }
        if self.asleep && !c.waking {
            let wake = button("cluster-wake", "Wake it up", false).on_click(cx.listener(|t, _, _, cx| {
                t.cluster.resting = false;
                t.follow_cluster(true, cx);
                cx.notify();
            }));
            return empty_state("wheel", "Asleep", "Nothing runs in the cluster, so the VM is off. It wakes up by itself when you use kubectl.").child(div().mt_3().child(wake)).into_any_element();
        }
        if c.waking || c.pods.is_none() || c.services.is_none() {
            return empty_state("wheel", if c.waking { "Waking up…" } else { "Loading…" }, "").into_any_element();
        }
        empty_state("wheel", "Nothing in the cluster yet", "Pods and services show up here once you make some, for example with")
            .child(div().w(px(440.)).max_w_full().flex().justify_center().child(self.command_line(&format!("{} kubectl create deployment web --image nginx", crate::channel::context()), cx)))
            .into_any_element()
    }

    fn render_pod(&mut self, p: Pod, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.follow_events(&p, cx);
        let row = Row::Kube(pod_key(&p));
        let bar = top_bar()
            .child(pane_title(p.name.clone()))
            .child(self.tab_bar(cx))
            .child(div().flex_none().w(px(4.)))
            .child(icon_button("pod-del", "delete", 14., tip_keys("Delete pod", "⌘⌫")).on_click(cx.listener(move |t, _, _, cx| t.ask_delete(&row, cx))));
        let body = if self.tab == Tab::Logs { self.render_pod_logs(&p, cx) } else { self.render_pod_info(&p, cx) };
        let _ = window;
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).children(self.pod_trouble(&p)).into_any_element()
    }

    /// Docker runs a pod's containers, so their logs are read as those of any other.
    fn render_pod_logs(&mut self, p: &Pod, cx: &mut Context<Self>) -> AnyElement {
        let of: Vec<(String, SharedString, bool)> = p.parts.iter().filter_map(|c| Some((c.id.clone()?, SharedString::from(c.name.clone()), c.running))).collect();
        if of.is_empty() {
            return empty_state("note", "No log yet", "Its containers haven't started.").into_any_element();
        }
        if !self.walking {
            self.logs.update(cx, |l, cx| l.show(&of, cx));
        } else if !self.logs.read(cx).is_of(&of) {
            return div().flex_1().into_any_element();
        }
        div().flex_1().min_h_0().child(self.logs.clone()).into_any_element()
    }

    /// What's wrong with a pod, and why.
    fn pod_trouble(&self, p: &Pod) -> Option<AnyElement> {
        let c = Some(&p.condition).filter(|c| c.health == Health::Bad)?;
        // What Kubernetes has just said is often only that it's waiting. What happened before says more.
        let events = self.cluster.events.iter().filter(|e| e.uid == p.uid).flat_map(|e| e.list.iter().flatten());
        let told = || events.clone().find(|e| e.warning && !e.says.starts_with("It ended soon") && !e.says.starts_with("Getting its image failed")).map(|e| e.says.clone());
        let why = c.why.clone().filter(|w| !w.starts_with("Back-off")).or_else(told).unwrap_or_default();
        Some(div().flex_none().m_2().child(notice("alert", red(), c.says.clone(), why)).into_any_element())
    }

    fn render_pod_info(&mut self, p: &Pod, cx: &mut Context<Self>) -> AnyElement {
        let image = p.parts.iter().find(|p| !p.first).map_or(String::new(), |p| p.image.clone());
        let logo = self.logos.get(&image).copied().flatten();
        let header = detail_header(avatar(&image_base(&image), image_kind(&image), logo, None, 44.), p.name.clone(), p.owner.clone().map_or_else(|| "On its own".into(), |o| format!("Part of the {o}")), Some((p.condition.says.as_str(), color(p.condition.health))));
        let mut parts = info_card();
        for (i, c) in p.parts.iter().enumerate() {
            let restarts = (c.restarts > 0).then(|| plural(c.restarts as usize, "restart"));
            let first = c.first.then(|| "runs before the others".to_string());
            let sub = [Some(c.image.clone()), first, restarts].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            parts = parts.child(self.thing_row(format!("part-{i}"), &c.name, sub, Some(&c.condition), None, cx));
        }
        let services: Vec<Service> = self.cluster.services().iter().filter(|s| s.leads_to(p)).cloned().collect();
        let mut reached = info_card();
        for s in &services {
            reached = reached.child(self.service_row(s, cx));
        }
        let created = p.created.map_or("Unknown".into(), |c| format!("{} · {}", data::fmt_date(c), data::fmt_ago(c)));
        let details = info_card()
            .child(info_row("Namespace", p.space.clone()))
            .child(info_row("Created", created))
            .when(!p.ip.is_empty(), |d| d.child(self.fact("pod-ip".into(), "Address in the cluster", p.ip.clone(), cx)));
        let body = div()
            .id("pod-info")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .child(header)
            .child(section_label("Containers"))
            .child(parts)
            .when(!services.is_empty(), |d| d.child(section_label("Services")).child(reached))
            .child(section_label("What happened"))
            .child(self.events_card(p))
            .child(section_label("Details"))
            .child(details);
        body.into_any_element()
    }

    fn events_card(&self, p: &Pod) -> Div {
        let quiet = |words: &str| info_card().child(div().px_3().py_2().text_sm().text_color(muted()).child(words.to_string()));
        let Some(list) = self.cluster.events.as_ref().filter(|e| e.uid == p.uid).and_then(|e| e.list.as_ref()) else {
            return quiet(if self.asleep { "The VM is asleep, so that isn't known now." } else { "Looking…" });
        };
        if list.is_empty() {
            return quiet("Nothing in the last hour.");
        }
        let now = cluster::now();
        let mut card = info_card();
        for (i, e) in list.iter().enumerate() {
            let often = (e.times > 1).then(|| format!("{} times", e.times));
            let when = often.into_iter().chain(e.last.map(|l| cluster::age(l, now))).collect::<Vec<_>>().join(" · ");
            card = card.when(i > 0, |c| c.child(div().h(px(1.)).mx_3().bg(border()))).child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .px_3()
                    .py(px(7.))
                    .text_sm()
                    .child(div().pt(px(3.)).child(if e.warning { icon("alert", 13.).text_color(amber()) } else { icon("check", 13.).text_color(faint()) }))
                    .child(div().flex_1().min_w_0().text_color(if e.warning { text() } else { muted() }).child(e.says.clone()))
                    .child(div().flex_none().pt(px(1.)).text_xs().text_color(muted()).child(when)),
            );
        }
        card
    }

    /// A line of a card: a name, more about it, how it is, and where a click leads.
    fn thing_row(&self, id: String, title: &str, sub: String, condition: Option<&Condition>, to: Option<Row>, cx: &mut Context<Self>) -> impl IntoElement {
        let leads = to.is_some();
        div()
            .id(SharedString::from(id.clone()))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py(px(6.))
            .when_some(condition, |d, c| d.child(dot(color(c.health))))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(name(format!("{id}-name"), title).text_sm().text_color(text()))
                    .when(!sub.is_empty(), |d| d.child(name(format!("{id}-sub"), &sub).text_xs().text_color(muted()))),
            )
            .when_some(condition, |d, c| d.child(div().flex_none().text_xs().text_color(if c.health == Health::Bad { red() } else { muted() }).child(c.says.clone())))
            .when(leads, |d| d.cursor_pointer().hover(|s| s.bg(white(0.04))).child(icon("chevron_right", 12.).text_color(faint())))
            .when_some(to, |d, row| d.on_click(cx.listener(move |t, _, window, cx| t.go_to(Section::Kubernetes, &row, window, cx))))
    }

    fn service_row(&self, s: &Service, cx: &mut Context<Self>) -> impl IntoElement {
        let places: Vec<String> = self.cluster.doors(s).filter_map(|p| p.here).map(|p| format!("localhost:{p}")).collect();
        let sub = if places.is_empty() { "Only inside the cluster".into() } else { places.join(", ") };
        self.thing_row(format!("to-{}", service_key(s)), &s.name, sub, None, Some(Row::Kube(service_key(s))), cx)
    }

    fn render_service(&mut self, s: Service, cx: &mut Context<Self>) -> AnyElement {
        let bar = top_bar().child(pane_title(s.name.clone()));
        let doors: Vec<cluster::Port> = self.cluster.doors(&s).cloned().collect();
        let kind = match s.kind.as_str() {
            "LoadBalancer" | "NodePort" => "Reached from your Mac and inside the cluster",
            "ExternalName" => "Another name for something outside the cluster",
            _ => "Reached inside the cluster",
        };
        let header = detail_header(avatar(&s.name, "network", None, None, 44.), s.name.clone(), kind.into(), None);
        let mut here = info_card();
        for (i, p) in doors.iter().enumerate() {
            here = here.child(self.door_row(i, p, cx));
        }
        // It wants a port of the Mac that something else has.
        for p in s.ports.iter().filter(|p| p.here.is_some() && !doors.contains(p)) {
            let words = format!("Port {} on localhost leads to another service.", p.here.unwrap_or_default());
            here = here.child(div().px_3().py_2().text_sm().text_color(amber()).child(words));
        }
        let wants = s.ports.iter().any(|p| p.here.is_some());
        let pods: Vec<Pod> = self.cluster.pods().iter().filter(|p| s.leads_to(p)).cloned().collect();
        let mut behind = info_card();
        if pods.is_empty() {
            behind = behind.child(div().px_3().py_2().text_sm().text_color(muted()).child("No pod, so nothing answers."));
        }
        for p in &pods {
            behind = behind.child(self.thing_row(format!("to-{}", pod_key(p)), &p.name, String::new(), Some(&p.condition), Some(Row::Kube(pod_key(p))), cx));
        }
        let ports: Vec<String> = s.ports.iter().map(|p| if p.proto == "tcp" { p.port.to_string() } else { format!("{} ({})", p.port, p.proto) }).collect();
        let details = info_card()
            .child(info_row("Namespace", s.space.clone()))
            .child(self.fact("service-domain".into(), "Name in the cluster", s.domain(), cx))
            .when_some(s.outside.clone(), |d, o| d.child(info_row("Leads to", o)))
            .when(!s.ip.is_empty(), |d| d.child(self.fact("service-ip".into(), "Address in the cluster", s.ip.clone(), cx)))
            .when(!ports.is_empty(), |d| d.child(info_row(if ports.len() == 1 { "Port" } else { "Ports" }, ports.join(", "))));
        let body = div()
            .id("service-info")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .child(header)
            .when(wants, |d| d.child(section_label("On your Mac")).child(here))
            .child(section_label("Details"))
            .child(details)
            .when(s.outside.is_none(), |d| d.child(section_label("Pods behind it")).child(behind));
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).into_any_element()
    }

    /// Where a service answers on the Mac, to open or to copy.
    fn door_row(&self, i: usize, p: &cluster::Port, cx: &mut Context<Self>) -> impl IntoElement {
        let (place, url) = (format!("localhost:{}", p.here.unwrap_or_default()), link(p));
        let copied = self.copied.as_ref().is_some_and(|c| c.as_ref() == place.as_str());
        let (copy, opens) = (place.clone(), url.is_some());
        div()
            .flex()
            .items_center()
            .h(px(34.))
            .pl_3()
            .pr_1()
            .text_sm()
            .child(
                div()
                    .id(("door", i))
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap_2()
                    .text_color(text())
                    .when(opens, |d| d.cursor_pointer().hover(|s| s.text_color(accent())).tooltip(tip("Open in browser")).child(icon("globe", 13.).text_color(muted())))
                    .child(place)
                    .when(!opens, |d| d.child(div().text_xs().text_color(muted()).child(p.proto.clone())))
                    .when_some(url, |d, url| d.on_click(move |_, _, _| data::open_url(&url))),
            )
            .child(icon_button(format!("door-copy-{i}"), if copied { "check" } else { "copy" }, 13., if copied { "Copied" } else { "Copy" }).on_click(cx.listener(move |t, _, _, cx| t.copy(copy.clone(), cx))))
    }
}
