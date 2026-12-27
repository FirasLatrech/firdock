//! Docker's networks: the list, who is on one of them and how to reach them, and the sheet that makes one.
use super::*;
use crate::menu::{self, At, Item};
use crate::networks::{self, Network, Place};

#[derive(Default)]
pub(super) struct Networks {
    /// None until something is known.
    list: Option<Vec<Network>>,
    asked: bool,
    error: Option<String>,
    selected: Option<String>,
    /// The names of containers on each network, by container. Docker is asked for them when they're shown.
    names: HashMap<String, Vec<(String, Vec<String>)>>,
    sheet: Option<NewNetwork>,
    /// The network that gets a container, while that's being picked.
    joining: Option<String>,
}

struct NewNetwork {
    name: Entity<TextInput>,
    subnet: Entity<TextInput>,
    internal: bool,
    working: bool,
    error: Option<String>,
}

/// What Docker's own networks are for.
fn about(n: &Network) -> Option<&'static str> {
    match n.name.as_str() {
        "bridge" => Some("Where containers go that weren't given a network. They reach each other by address only. On a network of your own they also find each other by name."),
        "host" => Some("Containers here share the VM's own network and have no address of their own."),
        "none" => Some("Containers here have no network at all."),
        _ => None,
    }
}

impl Networks {
    /// How many there are apart from Docker's own.
    pub(super) fn own(&self) -> usize {
        self.list.iter().flatten().filter(|n| !n.built_in()).count()
    }
}

impl Root {
    /// Takes the list along with the others. An engine from before an update doesn't send it.
    pub(super) fn take_networks(&mut self, list: Option<Vec<Network>>) -> bool {
        let changed = list.is_some() && list != self.networks.list;
        if changed {
            self.networks.list = list;
            self.networks.error = None;
        }
        // Whatever happened may have given containers other names.
        self.networks.names.clear();
        changed
    }

    fn load_networks(&mut self, cx: &mut Context<Self>) {
        self.networks.asked = true;
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async { networks::load() }).await;
            let _ = this.update(cx, |t, cx| {
                match r {
                    Ok(l) => t.networks.list = Some(l),
                    Err(e) => t.networks.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Changes something about networks in the background. When it's done, the list is right again.
    fn change_network(&mut self, what: impl FnOnce() -> Result<(), String> + Send + 'static, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async { what() }).await;
            let _ = this.update(cx, |t, cx| {
                match r {
                    Ok(()) => t.load_networks(cx),
                    Err(e) => t.show_error(e, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn delete_network(&mut self, id: String, cx: &mut Context<Self>) {
        if self.networks.selected.as_ref() == Some(&id) {
            self.networks.selected = None;
        }
        self.change_network(move || networks::delete(&id), cx);
    }

    pub(super) fn leave_network(&mut self, network: String, container: String, cx: &mut Context<Self>) {
        self.change_network(move || networks::disconnect(&network, &container), cx);
    }

    /// Who is on a network, those that run first. A stopped container keeps its place.
    fn members(&self, network: &str) -> Vec<(Container, Place)> {
        let mut all: Vec<_> = self.containers.iter().filter_map(|c| Some((c.clone(), c.networks.iter().find(|p| p.network == network)?.clone()))).collect();
        all.sort_by_key(|(c, _)| !c.running());
        all
    }

    fn ask_to_delete_network(&mut self, n: &Network, cx: &mut Context<Self>) {
        let members = self.members(&n.id);
        let on: Vec<&str> = members.iter().filter(|(c, _)| c.running()).map(|(c, _)| c.label()).collect();
        if !on.is_empty() {
            return self.show_error(format!("{} is in use by {}. Stop or disconnect {} first.", n.name, some_of(&on), if on.len() == 1 { "it" } else { "them" }), cx);
        }
        let off: Vec<&str> = members.iter().map(|(c, _)| c.label()).collect();
        let body = match off.len() {
            0 => "No container uses it.".to_string(),
            1 => format!("{} is stopped and was made for it. It won't start any more.", off[0]),
            _ => format!("{} are stopped and were made for it. They won't start any more.", some_of(&off)),
        };
        self.confirm = Some(Confirm { title: format!("Delete the network {}?", n.name), body, action: Action::DeleteNetwork(n.id.clone()) });
        cx.notify();
    }

    pub(super) fn render_networks(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.networks.list.is_none() && !self.networks.asked && !self.asleep {
            self.load_networks(cx);
        }
        let Some(list) = self.networks.list.clone() else {
            return match &self.networks.error {
                Some(e) => empty_state("alert", "Couldn't load the networks", e).child(div().mt_3().child(button("net-retry", "Try again", false).on_click(cx.listener(|t, _, _, cx| {
                    t.networks.error = None;
                    t.load_networks(cx);
                    cx.notify();
                })))),
                None if self.asleep => empty_state("network", "Asleep", "The VM is off, so the networks aren't known yet. They show up once something runs."),
                None => empty_state("network", "Loading…", ""),
            }
            .into_any_element();
        };
        let shown: Vec<Network> = list.into_iter().filter(|n| self.matches(&n.name) || n.subnets.iter().any(|(s, _)| self.matches(s))).collect();
        if shown.is_empty() {
            return div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(no_matches()).into_any_element();
        }
        let mut rows = div().id("networks").flex().flex_col().flex_1().gap(px(1.)).overflow_y_scroll().px_2().pb_2();
        let mut own = true;
        for n in shown {
            if own && n.built_in() {
                own = false;
                rows = rows.child(section_label("Made by Docker").flex_none().px_2());
            }
            let users = self.members(&n.id).iter().filter(|(c, _)| c.running()).count();
            let sub = [Some(match users {
                0 => "unused".to_string(),
                1 => "1 container".into(),
                u => format!("{u} containers"),
            }), n.subnets.first().map(|(s, _)| s.clone()), n.internal.then(|| "internal".into())].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            let selected = self.networks.selected.as_ref() == Some(&n.id);
            let group = SharedString::from(format!("n-{}", n.id));
            let (pick, gone, this) = (n.id.clone(), n.clone(), n.clone());
            rows = rows.child(
                div()
                    .id(SharedString::from(format!("net-{}", n.id)))
                    .group(group.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .pl(px(10.))
                    .pr_1()
                    .h(px(48.))
                    .rounded_lg()
                    .when(selected, |d| d.bg(white(0.06)))
                    .when(!selected, |d| d.hover(|s| s.bg(white(0.035))))
                    .child(avatar(&n.name, "network", None, (users > 0).then(green), 30.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().text_color(text()).child(n.name.clone()))
                            .child(div().truncate().text_xs().text_color(muted()).child(sub)),
                    )
                    .when(!n.built_in(), |d| {
                        d.child(row_action(format!("del-{}", n.id), "delete", "Delete network", &group).on_click(cx.listener(move |t, _, _, cx| {
                            cx.stop_propagation();
                            t.ask_to_delete_network(&gone, cx);
                        })))
                    })
                    .on_mouse_down(MouseButton::Right, cx.listener(move |t, e: &MouseDownEvent, window, cx| {
                        let items = t.network_menu(&this, cx);
                        menu::open(At::Point(e.position), items, window, cx);
                    }))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.networks.selected = Some(pick.clone());
                        cx.notify();
                    })),
            );
        }
        div().flex().flex_col().flex_1().min_h_0().child(self.search_box(cx)).child(rows).into_any_element()
    }

    fn network_menu(&self, n: &Network, cx: &mut Context<Self>) -> Vec<Item> {
        let (name, id, join, gone) = (n.name.clone(), n.id.clone(), n.id.clone(), n.clone());
        vec![
            Item::new("Copy name").icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(name.clone(), cx))),
            Item::new("Copy ID").icon("copy").on_click(cx.listener(move |t, _, _, cx| t.copy(id.clone(), cx))),
            Item::separator(),
            Item::new("Connect a container…").icon("plus").on_click(cx.listener(move |t, _, _, cx| {
                t.networks.joining = Some(join.clone());
                cx.notify();
            }))
            .enabled(n.joinable()),
            Item::new("Delete…").icon("delete").danger().on_click(cx.listener(move |t, _, _, cx| t.ask_to_delete_network(&gone, cx))).enabled(!n.built_in()),
        ]
    }

    /// Asks Docker for the names of the containers on this network, once.
    fn load_names(&mut self, members: &[(Container, Place)], cx: &mut Context<Self>) {
        let new: Vec<String> = members.iter().filter(|(c, _)| c.running() && !self.networks.names.contains_key(&c.id)).map(|(c, _)| c.id.clone()).collect();
        if new.is_empty() || self.asleep {
            return;
        }
        for id in &new {
            self.networks.names.insert(id.clone(), Vec::new());
        }
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { new.into_iter().map(|id| (id.clone(), networks::names(&id))).collect::<Vec<_>>() }).await;
            let _ = this.update(cx, |t, cx| {
                t.networks.names.extend(found);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_network(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(n) = self.networks.list.iter().flatten().find(|n| Some(&n.id) == self.networks.selected.as_ref()).cloned() else {
            return empty_state("network", "Nothing selected", "Select a network to see who is on it and how to reach them.").into_any_element();
        };
        let members = self.members(&n.id);
        // Only a network of one's own has names.
        if !n.built_in() {
            self.load_names(&members, cx);
        }
        let (gone, join) = (n.clone(), n.id.clone());
        let bar = top_bar()
            .child(pane_title(n.name.clone()))
            .when(n.joinable(), |d| {
                d.child(icon_button("net-join", "plus", 14., "Connect a container").on_click(cx.listener(move |t, _, _, cx| {
                    t.networks.joining = Some(join.clone());
                    cx.notify();
                })))
            })
            .when(!n.built_in(), |d| d.child(icon_button("net-del", "delete", 14., "Delete network").on_click(cx.listener(move |t, _, _, cx| t.ask_to_delete_network(&gone, cx)))));
        let kind = match (&n.project, n.built_in()) {
            (Some(p), _) => format!("Made by Compose for {p}"),
            (_, true) => "Made by Docker".into(),
            _ => "Your own".into(),
        };
        let running = members.iter().any(|(c, _)| c.running());
        let header = detail_header(avatar(&n.name, "network", None, None, 44.), n.name.clone(), kind, Some(if running { ("In use", green()) } else { ("Unused", muted()) }));
        let mut cards = div().flex().flex_col().gap_2();
        if members.is_empty() {
            cards = cards.child(info_card().child(div().px_3().py_2().text_sm().text_color(muted()).child("No container is on this network.")));
        }
        for (c, place) in &members {
            cards = cards.child(self.member_card(&n, c, place, cx));
        }
        let mut details = info_card();
        for (i, (subnet, gateway)) in n.subnets.iter().enumerate() {
            details = details.child(self.fact(format!("subnet-{i}"), "Subnet", subnet.clone(), cx));
            if !gateway.is_empty() {
                details = details.child(self.fact(format!("gateway-{i}"), "Gateway", gateway.clone(), cx));
            }
        }
        let outside = match (n.driver.as_str(), n.internal) {
            ("null", _) => "None".to_string(),
            (_, true) => "No, containers only reach each other".into(),
            _ => "Yes".into(),
        };
        details = details
            .child(info_row("Reaches the internet", outside))
            .child(info_row("Driver", n.driver.clone()))
            .when_some(n.created.filter(|_| !n.built_in()), |d, c| d.child(info_row("Created", format!("{} · {}", data::fmt_date(c), data::fmt_ago(c)))))
            .child(self.fact("net-id".into(), "ID", n.id.chars().take(12).collect(), cx));
        let body = div()
            .id("network-info")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .p_4()
            .child(header)
            .when_some(about(&n), |d, a| d.child(div().mt_2().px_1().text_sm().text_color(muted()).child(a)))
            .child(section_label("Containers"))
            .child(cards)
            .child(section_label("Details"))
            .child(details);
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(bar).child(body).into_any_element()
    }

    /// A row with a value to copy.
    pub(super) fn fact(&self, id: String, label: &str, value: String, cx: &mut Context<Self>) -> impl IntoElement {
        let copied = self.copied.as_ref().is_some_and(|c| c.as_ref() == value.as_str());
        let v = value.clone();
        div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(32.))
            .pl_3()
            .pr_1()
            .text_sm()
            .child(div().flex_none().text_color(muted()).child(label.to_string()))
            .child(div().flex_1().min_w_0().truncate().text_right().text_color(text()).child(value))
            .child(icon_button(id, if copied { "check" } else { "copy" }, 13., if copied { "Copied" } else { "Copy" }).on_click(cx.listener(move |t, _, _, cx| t.copy(v.clone(), cx))))
    }

    /// Something to open or to copy: an address, a name, a port.
    fn chip(&self, id: String, label: String, url: Option<String>, cx: &mut Context<Self>) -> impl IntoElement {
        let copied = self.copied.as_ref().is_some_and(|c| c.as_ref() == label.as_str());
        let copy = label.clone();
        let group = SharedString::from(format!("chip-{id}"));
        let opens = url.is_some();
        div()
            .group(group.clone())
            .flex()
            .items_center()
            .min_w_0()
            .h(px(24.))
            .pl_2()
            .pr(px(1.))
            .gap_1()
            .rounded_md()
            .bg(white(0.05))
            .text_xs()
            .child(
                div()
                    .id(SharedString::from(format!("{id}-open")))
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .text_color(text())
                    .when(opens, |d| d.cursor_pointer().hover(|s| s.text_color(accent())).tooltip(tip("Open in browser")))
                    .when(opens, |d| d.child(icon("globe", 11.).text_color(muted())))
                    .child(div().min_w_0().truncate().child(label))
                    .when_some(url, |d, url| d.on_click(cx.listener(move |_, _, _, _| data::open_url(&url)))),
            )
            .child(icon_button(format!("{id}-copy"), if copied { "check" } else { "copy" }, 10., if copied { "Copied" } else { "Copy" }).on_click(cx.listener(move |t, _, _, cx| t.copy(copy.clone(), cx))))
    }

    /// One container on a network: where it is, what it's called there, and what the Mac can open of it.
    fn member_card(&self, n: &Network, c: &Container, place: &Place, cx: &mut Context<Self>) -> impl IntoElement {
        let running = c.running();
        let logo = self.logos.get(&c.image).copied().flatten();
        let (open, network, id, name) = (c.id.clone(), n.id.clone(), c.id.clone(), c.label().to_string());
        let network_name = n.name.clone();
        let key = |what: &str| format!("{what}-{}-{}", c.id, n.id);
        let addresses: Vec<AnyElement> = [&place.address, &place.address6].into_iter().filter(|a| !a.is_empty()).enumerate().map(|(i, a)| div().flex_none().child(self.chip(key(&format!("ip{i}")), a.clone(), None, cx)).into_any_element()).collect();
        let head = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id(SharedString::from(format!("member-{}", c.id)))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.8))
                    .tooltip(tip("Show the container"))
                    .child(avatar(&image_base(&c.image), image_kind(&c.image), logo, None, 22.))
                    .child(div().min_w_0().truncate().text_sm().text_color(text()).child(name.clone()))
                    .when(!running, |d| d.child(div().flex_none().text_xs().text_color(muted()).child("stopped")))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.section = Section::Containers;
                        t.selected = Some(open.clone());
                        cx.notify();
                    })),
            )
            .children(addresses)
            .when(n.joinable(), |d| {
                d.child(icon_button(format!("leave-{}", c.id), "x", 12., "Disconnect").on_click(cx.listener(move |t, _, _, cx| {
                    t.confirm = Some(Confirm {
                        title: format!("Disconnect {name} from {network_name}?"),
                        body: "It loses its connections there, and the others can't reach it any more. You can connect it again.".into(),
                        action: Action::LeaveNetwork(network.clone(), id.clone()),
                    });
                    cx.notify();
                })))
            });
        let line = |label: &str, chips: Vec<AnyElement>| div().flex().gap_2().child(div().flex_none().w(px(68.)).pt(px(4.)).text_xs().text_color(muted()).child(label.to_string())).child(div().flex().flex_wrap().flex_1().min_w_0().gap_1().children(chips));
        let names = self.networks.names.get(&c.id).into_iter().flatten().filter(|(id, _)| *id == n.id).flat_map(|(_, names)| names);
        let names: Vec<AnyElement> = names.enumerate().map(|(i, a)| self.chip(key(&format!("name{i}")), a.clone(), None, cx).into_any_element()).collect();
        // Without a port, nothing answers. A database has one, but nothing for a browser.
        let page = !c.ports.is_empty() && image_kind(&c.image) != "drive";
        let mut mac: Vec<AnyElement> = Vec::new();
        for (i, d) in std::iter::once(c.domain()).chain(c.domains.iter().cloned()).enumerate() {
            let url = page.then(|| format!("https://{d}"));
            mac.push(self.chip(key(&format!("dom{i}")), d, url, cx).into_any_element());
        }
        for (i, (port, udp)) in published(&c.ports).into_iter().enumerate() {
            let at = format!("localhost:{port}");
            let url = (page && !udp).then(|| format!("http://{at}"));
            mac.push(self.chip(key(&format!("port{i}")), at, url, cx).into_any_element());
        }
        info_card()
            .p_2()
            .gap_2()
            .child(head)
            .when(!names.is_empty(), |d| d.child(line("Names", names)))
            .when(running, |d| d.child(line("On the Mac", mac)))
    }

    pub(super) fn open_new_network(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| TextInput::new("my-network", cx));
        let subnet = cx.new(|cx| TextInput::new("Docker picks one", cx));
        for field in [&name, &subnet] {
            cx.observe(field, |_, _, cx| cx.notify()).detach();
        }
        name.update(cx, |i, cx| i.enter(window, cx));
        self.networks.sheet = Some(NewNetwork { name, subnet, internal: false, working: false, error: None });
        cx.notify();
    }

    fn create_network(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.networks.sheet.as_mut() else { return };
        let (name, subnet, internal) = (s.name.read(cx).value.clone(), s.subnet.read(cx).value.trim().to_string(), s.internal);
        (s.working, s.error) = (true, None);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { networks::create(&name, &subnet, internal) }).await;
            let _ = this.update(cx, |t, cx| {
                match r {
                    Ok(id) => {
                        t.networks.sheet = None;
                        t.networks.selected = Some(id);
                        t.load_networks(cx);
                    }
                    Err(e) => {
                        if let Some(s) = t.networks.sheet.as_mut() {
                            (s.working, s.error) = (false, Some(e));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The sheet for a new network, or the list of containers that can join one.
    pub(super) fn render_network_sheet(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(network) = self.networks.joining.clone() {
            return self.render_join(network, cx);
        }
        let s = self.networks.sheet.as_ref()?;
        let (name, subnet) = (s.name.read(cx).value.clone(), s.subnet.read(cx).value.trim().to_string());
        let known = self.networks.list.as_deref().unwrap_or_default();
        let bad_name = networks::check_name(&name, known).filter(|_| !name.is_empty());
        let bad_subnet = networks::check_subnet(&subnet);
        let ready = !name.is_empty() && bad_name.is_none() && bad_subnet.is_none() && !s.working;
        let (internal, working, error) = (s.internal, s.working, s.error.clone());
        let (name_field, subnet_field) = (field(&s.name, bad_name, window, cx), field(&s.subnet, bad_subnet, window, cx));
        Some(
            overlay()
                .on_key_down(cx.listener(move |t, e: &KeyDownEvent, _, cx| {
                    match e.keystroke.key.as_str() {
                        "escape" => t.networks.sheet = None,
                        "enter" if ready => t.create_network(cx),
                        _ => return,
                    }
                    cx.notify();
                }))
                .child(
                    modal_card(400.)
                        .child(div().text_color(text()).child("New network"))
                        .child(div().mt_1().text_sm().text_color(muted()).child("Containers on it find each other by name."))
                        .child(section_label("Name"))
                        .child(name_field)
                        .child(section_label("Subnet"))
                        .child(subnet_field)
                        .child(
                            div()
                                .id("n-internal")
                                .mt_3()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_sm()
                                .cursor_pointer()
                                .text_color(if internal { text() } else { muted() })
                                .child(icon("check", 13.).text_color(if internal { accent() } else { faint() }))
                                .child("No way to the internet or the Mac")
                                .on_click(cx.listener(|t, _, _, cx| {
                                    if let Some(s) = t.networks.sheet.as_mut() {
                                        s.internal = !s.internal;
                                    }
                                    cx.notify();
                                })),
                        )
                        .children(error.map(|e| div().mt_3().text_sm().text_color(red()).child(e)))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .mt_4()
                                .child(button("n-cancel", "Cancel", false).on_click(cx.listener(|t, _, _, cx| {
                                    t.networks.sheet = None;
                                    cx.notify();
                                })))
                                .child(button("n-create", if working { "Creating…" } else { "Create" }, true).when(!ready, |d| d.opacity(0.4)).on_click(cx.listener(move |t, _, _, cx| {
                                    if ready {
                                        t.create_network(cx);
                                    }
                                }))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_join(&mut self, network: String, cx: &mut Context<Self>) -> Option<AnyElement> {
        let n = self.networks.list.iter().flatten().find(|n| n.id == network)?.clone();
        // A container on the VM's or another's network can't have one more.
        let free = |c: &&Container| !matches!(c.network_mode.as_str(), "host" | "none") && !c.network_mode.starts_with("container:");
        let mut others: Vec<Container> = self.containers.iter().filter(|c| c.networks.iter().all(|p| p.network != network)).filter(free).cloned().collect();
        others.sort_by_key(|c| !c.running());
        let mut rows = div().id("join-rows").flex().flex_col().mt_3().max_h(px(300.)).overflow_y_scroll();
        for c in &others {
            let logo = self.logos.get(&c.image).copied().flatten();
            let (network, id, service, name) = (network.clone(), c.id.clone(), c.service.clone(), c.label().to_string());
            let on = n.name.clone();
            rows = rows.child(
                div()
                    .id(SharedString::from(format!("join-{}", c.id)))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .h(px(36.))
                    .px_2()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(white(0.05)))
                    .child(avatar(&image_base(&c.image), image_kind(&c.image), logo, None, 22.))
                    .child(div().flex_1().min_w_0().truncate().text_sm().text_color(text()).child(name.clone()))
                    .child(div().flex_none().text_xs().text_color(muted()).child(c.project.clone().unwrap_or_else(|| if c.running() { String::new() } else { "stopped".into() })))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.networks.joining = None;
                        let (network, id, service) = (network.clone(), id.clone(), service.clone());
                        t.change_network(move || networks::connect(&network, &id, service.as_deref()), cx);
                        t.show_info(format!("Connecting {name} to {on}"), cx);
                    })),
            );
        }
        let close = |t: &mut Root, cx: &mut Context<Root>| {
            t.networks.joining = None;
            cx.notify();
        };
        Some(
            overlay()
                .on_click(cx.listener(move |t, _, _, cx| close(t, cx)))
                .child(
                    modal_card(380.)
                        .child(div().text_color(text()).child(format!("Connect to {}", n.name)))
                        .child(div().mt_1().text_sm().text_color(muted()).child(if others.is_empty() { "Every container that can join is on this network already." } else { "It keeps the networks it has." }))
                        .child(rows)
                        .child(div().flex().justify_end().mt_4().child(button("join-cancel", "Cancel", false).on_click(cx.listener(move |t, _, _, cx| close(t, cx))))),
                )
                .into_any_element(),
        )
    }
}

/// "db, api and 3 others"
fn some_of(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} others", rest.len()),
    }
}

/// The ports on the Mac, from "8080 → 80/tcp", and whether each is UDP.
fn published(ports: &[String]) -> Vec<(u16, bool)> {
    let mut all: Vec<(u16, bool)> = ports.iter().filter_map(|p| Some((p.split_once(" → ")?.0.parse().ok()?, p.ends_with("/udp")))).collect();
    all.sort();
    all.dedup();
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn names_and_ports_in_words() {
        assert_eq!([&["a"][..], &["a", "b"], &["a", "b", "c"], &["a", "b", "c", "d"]].map(some_of), ["a", "a and b", "a, b and c", "a, b and 2 others"]);
        let ports = ["8080 → 80/tcp", "53 → 53/udp", "443/tcp", "8080 → 80/tcp"].map(String::from);
        assert_eq!(published(&ports), [(53, true), (8080, false)]);
    }
}
