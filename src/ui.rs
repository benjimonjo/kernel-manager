//! GTK 4 / libadwaita user interface.

use crate::util::*;
use adw::prelude::*;
use gtk::{gio, glib};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::rc::Rc;

const APP_ID: &str = "io.github.local.KernelManager";
const KERNEL_PKGS: [&str; 2] = ["kernel-16k", "kernel"];
/// Stock Fedora kernels lack Apple Silicon support and won't boot on Asahi.
const HIDDEN_REPOS: [&str; 3] = ["fedora", "updates", "updates-testing"];

#[derive(Deserialize, Clone, Default)]
struct ListData {
    entries: Vec<HashMap<String, String>>,
    default_index: String,
    kernels: Vec<String>,
    initrds: Vec<String>,
    updatedefault: bool,
    running: String,
}

struct Entry {
    f: HashMap<String, String>,
    packages: Vec<String>,
}

impl Entry {
    fn get(&self, k: &str) -> &str {
        self.f.get(k).map(String::as_str).unwrap_or("")
    }
}

/// (name, evr, repo) rows plus the set of installed "name evr".
type Available = (Vec<(String, String, String)>, HashSet<String>);

enum HelperMsg {
    Line(String),
    Exit(Option<i32>),
}

type DoneCb = Box<dyn FnOnce(&Rc<App>, Value)>;

struct App {
    window: adw::ApplicationWindow,
    installed_page: adw::PreferencesPage,
    installed_groups: RefCell<Vec<adw::PreferencesGroup>>,
    avail_page: adw::PreferencesPage,
    avail_group: RefCell<Option<adw::PreferencesGroup>>,
    avail_rows: RefCell<Vec<(adw::ActionRow, String)>>,
    search: gtk::SearchEntry,
    log_view: gtk::TextView,
    log_btn: gtk::ToggleButton,
    toasts: adw::ToastOverlay,
    spinner: adw::Spinner,
    refresh_btn: gtk::Button,
    helper_in: RefCell<Option<ChildStdin>>,
    next_id: Cell<u64>,
    cbs: RefCell<HashMap<u64, DoneCb>>,
    state: RefCell<ListData>,
}

pub fn run() {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(|a| {
        if let Some(w) = a.active_window() {
            w.present();
            return;
        }
        App::new(a).window.present();
    });
    app.run_with_args::<&str>(&[]);
}

fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

fn button(label: &str, class: Option<&str>) -> gtk::Button {
    let b = gtk::Button::builder().label(label).valign(gtk::Align::Center).build();
    if let Some(c) = class {
        b.add_css_class(c);
    }
    b
}

fn load_available() -> Available {
    let mut argv = vec!["dnf", "repoquery", "--available", "--queryformat", "%{name} %{evr} %{repoid}\n"];
    argv.extend(KERNEL_PKGS);
    let mut rows: Vec<(String, String, String)> = sh(&argv)
        .lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            (p.len() == 3 && KERNEL_PKGS.contains(&p[0]) && !HIDDEN_REPOS.contains(&p[2]))
                .then(|| (p[0].to_string(), p[1].to_string(), p[2].to_string()))
        })
        .collect();
    rows.sort_by(|a, b| cmp_evr(&b.1, &a.1).then_with(|| a.0.cmp(&b.0)));
    let mut q = vec!["rpm", "-qa", "--qf", "%{NAME} %{VERSION}-%{RELEASE}\n"];
    q.extend(KERNEL_PKGS);
    let installed = sh(&q).lines().map(str::to_string).collect();
    (rows, installed)
}

impl App {
    fn new(application: &adw::Application) -> Rc<Self> {
        let window = adw::ApplicationWindow::builder()
            .application(application)
            .title("Kernel Manager")
            .default_width(820)
            .default_height(760)
            .build();

        let stack = adw::ViewStack::new();
        stack.set_vexpand(true);
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(
            &adw::ViewSwitcher::builder().stack(&stack).policy(adw::ViewSwitcherPolicy::Wide).build(),
        ));
        let refresh_btn = gtk::Button::builder().icon_name("view-refresh-symbolic").tooltip_text("Reload").build();
        header.pack_start(&refresh_btn);
        let spinner = adw::Spinner::new();
        spinner.set_visible(false);
        header.pack_start(&spinner);
        let log_btn = gtk::ToggleButton::builder()
            .icon_name("utilities-terminal-symbolic")
            .tooltip_text("Show command log")
            .build();
        header.pack_end(&log_btn);

        let installed_page = adw::PreferencesPage::new();
        stack.add_titled_with_icon(&installed_page, Some("installed"), "Installed", "drive-harddisk-symbolic");

        let avail_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Filter, e.g. fairydust, asahi, 7.3.8")
            .margin_start(12)
            .margin_end(12)
            .margin_top(12)
            .build();
        avail_box.append(&search);
        let avail_page = adw::PreferencesPage::builder().vexpand(true).build();
        avail_box.append(&avail_page);
        stack.add_titled_with_icon(&avail_box, Some("available"), "Download", "folder-download-symbolic");

        let log_view = gtk::TextView::builder()
            .editable(false)
            .monospace(true)
            .cursor_visible(false)
            .wrap_mode(gtk::WrapMode::Char)
            .top_margin(6)
            .left_margin(8)
            .right_margin(8)
            .build();
        let log_scroll = gtk::ScrolledWindow::builder().child(&log_view).min_content_height(200).build();
        let log_reveal = gtk::Revealer::builder()
            .child(&log_scroll)
            .transition_type(gtk::RevealerTransitionType::SlideUp)
            .build();
        log_btn.bind_property("active", &log_reveal, "reveal-child").bidirectional().build();

        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&stack);
        body.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        body.append(&log_reveal);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&body));
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&toasts));
        window.set_content(Some(&view));

        let app = Rc::new(App {
            window,
            installed_page,
            installed_groups: RefCell::default(),
            avail_page,
            avail_group: RefCell::default(),
            avail_rows: RefCell::default(),
            search,
            log_view,
            log_btn,
            toasts,
            spinner,
            refresh_btn,
            helper_in: RefCell::default(),
            next_id: Cell::new(1),
            cbs: RefCell::default(),
            state: RefCell::default(),
        });

        let a = app.clone();
        app.refresh_btn.connect_clicked(move |_| a.refresh_all());
        let a = app.clone();
        app.search.connect_search_changed(move |_| a.apply_filter());
        let a = app.clone();
        app.window.connect_close_request(move |_| {
            if !a.cbs.borrow().is_empty() {
                a.toast("Wait for the running task to finish first.");
                return glib::Propagation::Stop;
            }
            a.helper_in.borrow_mut().take(); // EOF makes the helper exit
            glib::Propagation::Proceed
        });

        app.start_helper();
        app.refresh_all();
        app
    }

    // ------------------------------------------------------------ plumbing

    fn log(&self, text: &str) {
        let buf = self.log_view.buffer();
        buf.insert(&mut buf.end_iter(), &format!("{text}\n"));
        let mark = buf.create_mark(None, &buf.end_iter(), false);
        self.log_view.scroll_mark_onscreen(&mark);
    }

    fn toast(&self, text: &str) {
        self.toasts.add_toast(adw::Toast::builder().title(esc(text)).timeout(4).build());
    }

    fn busy_changed(&self) {
        let busy = !self.cbs.borrow().is_empty();
        self.spinner.set_visible(busy);
        self.refresh_btn.set_sensitive(!busy);
    }

    fn start_helper(self: &Rc<Self>) {
        // KM_HELPER_CMD lets you test the UI against a fake helper without root.
        let mut cmd = match std::env::var("KM_HELPER_CMD") {
            Ok(over) => {
                let parts: Vec<&str> = over.split_whitespace().collect();
                let mut c = Command::new(parts[0]);
                c.args(&parts[1..]);
                c
            }
            Err(_) => {
                let exe = std::env::current_exe().unwrap_or_else(|_| "kernel-manager".into());
                let mut c = Command::new("pkexec");
                c.arg(exe).arg("--helper");
                c
            }
        };
        let mut child = match cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => {
                self.log(&format!("Could not start helper: {e}"));
                self.helper_dead(None);
                return;
            }
        };
        *self.helper_in.borrow_mut() = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = async_channel::unbounded();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send_blocking(HelperMsg::Line(line)).is_err() {
                    return;
                }
            }
            let code = child.wait().ok().and_then(|s| s.code());
            let _ = tx.send_blocking(HelperMsg::Exit(code));
        });
        let this = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(msg) = rx.recv().await {
                match msg {
                    HelperMsg::Line(l) => this.dispatch(&l),
                    HelperMsg::Exit(code) => this.helper_dead(code),
                }
            }
        });
    }

    fn dispatch(self: &Rc<Self>, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        if let Some(s) = v.get("log").and_then(Value::as_str) {
            self.log(s);
        } else if v.get("done").is_some() {
            let id = v.get("id").and_then(Value::as_u64).unwrap_or(0);
            let cb = self.cbs.borrow_mut().remove(&id);
            self.busy_changed();
            if let Some(cb) = cb {
                cb(self, v);
            }
        }
    }

    fn helper_dead(self: &Rc<Self>, code: Option<i32>) {
        self.helper_in.borrow_mut().take();
        let pending: Vec<DoneCb> = self.cbs.borrow_mut().drain().map(|(_, cb)| cb).collect();
        self.busy_changed();
        for cb in pending {
            cb(self, json!({"rc": 1, "error": "Helper exited."}));
        }
        let msg = match code {
            Some(126) | Some(127) => "Authorization was cancelled or failed. Reopen the app to try again.".to_string(),
            Some(c) => format!("The privileged helper stopped (exit {c})."),
            None => "The privileged helper could not run.".to_string(),
        };
        self.log(&msg);
        let group = adw::PreferencesGroup::new();
        group.add(
            &adw::StatusPage::builder()
                .icon_name("dialog-password-symbolic")
                .title("No root access")
                .description(esc(&msg))
                .build(),
        );
        self.set_installed_groups(vec![group]);
    }

    fn call(self: &Rc<Self>, cmd: &str, args: Value, cb: impl FnOnce(&Rc<App>, Value) + 'static) {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let line = json!({"id": id, "cmd": cmd, "args": args}).to_string();
        let ok = match self.helper_in.borrow_mut().as_mut() {
            Some(w) => writeln!(w, "{line}").and_then(|_| w.flush()).is_ok(),
            None => false,
        };
        if !ok {
            cb(self, json!({"rc": 1, "error": "The privileged helper is not running."}));
            return;
        }
        self.cbs.borrow_mut().insert(id, Box::new(cb));
        self.busy_changed();
    }

    /// Run a helper command that changes something, then report and reload.
    fn act(self: &Rc<Self>, cmd: &str, args: Value, done_msg: &str, show_log: bool) {
        if show_log {
            self.log_btn.set_active(true);
        }
        let done_msg = done_msg.to_string();
        self.call(cmd, args, move |app, v| {
            if let Some(e) = v.get("error").and_then(Value::as_str) {
                app.log(&format!("ERROR: {e}"));
                app.toast(e);
            } else if v.get("rc").and_then(Value::as_i64) != Some(0) {
                app.toast(&format!("Failed (exit {}). See the log.", v["rc"]));
                app.log_btn.set_active(true);
            } else {
                app.toast(&done_msg);
            }
            app.refresh_all();
        });
    }

    fn confirm(
        self: &Rc<Self>,
        heading: &str,
        body: &str,
        label: &str,
        destructive: bool,
        f: impl Fn(&Rc<App>) + 'static,
    ) {
        let d = adw::AlertDialog::new(Some(heading), Some(body));
        d.add_response("cancel", "Cancel");
        d.add_response("ok", label);
        d.set_response_appearance(
            "ok",
            if destructive { adw::ResponseAppearance::Destructive } else { adw::ResponseAppearance::Suggested },
        );
        let this = self.clone();
        d.connect_response(None, move |_, r| {
            if r == "ok" {
                f(&this)
            }
        });
        d.present(Some(&self.window));
    }

    // ------------------------------------------------------------ loading

    fn refresh_all(self: &Rc<Self>) {
        self.call("list", json!({}), |app, v| {
            if let Some(e) = v.get("error").and_then(Value::as_str) {
                app.log(&format!("ERROR: {e}"));
                return;
            }
            let Ok(data) = serde_json::from_value::<ListData>(v["data"].clone()) else {
                app.log("ERROR: the helper sent an unexpected reply.");
                return;
            };
            let app = app.clone();
            glib::spawn_future_local(async move {
                let raw = data.entries.clone();
                let entries = gio::spawn_blocking(move || {
                    raw.into_iter()
                        .map(|f| {
                            let k = f.get("kernel").cloned().unwrap_or_default();
                            Entry { packages: owner_packages(release_of(&k)), f }
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default();
                app.build_installed(data, entries);
            });
        });
        let this = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(avail) = gio::spawn_blocking(load_available).await {
                this.build_available(avail);
            }
        });
    }

    // ------------------------------------------------------------ installed page

    fn set_installed_groups(&self, groups: Vec<adw::PreferencesGroup>) {
        for g in self.installed_groups.borrow_mut().drain(..) {
            self.installed_page.remove(&g);
        }
        for g in &groups {
            self.installed_page.add(g);
        }
        *self.installed_groups.borrow_mut() = groups;
    }

    fn build_installed(self: &Rc<Self>, data: ListData, entries: Vec<Entry>) {
        let running = format!("/boot/vmlinuz-{}", data.running);
        let mut groups = vec![];

        let boot = adw::PreferencesGroup::builder()
            .title("Boot entries")
            .description(esc(&format!("Running: {}", data.running)))
            .build();
        for e in &entries {
            boot.add(&self.entry_row(e, e.get("index") == data.default_index, e.get("kernel") == running));
        }
        if entries.is_empty() {
            boot.add(&adw::ActionRow::builder().title("No entries found (is grubby working?)").build());
        }
        groups.push(boot);

        let registered: HashSet<&str> = entries.iter().map(|e| e.get("kernel")).collect();
        let loose: Vec<&String> = data
            .kernels
            .iter()
            .filter(|k| !registered.contains(k.as_str()) && !k.contains("-rescue-"))
            .collect();
        if !loose.is_empty() {
            let g = adw::PreferencesGroup::builder()
                .title("Kernels in /boot without a boot entry")
                .description("For example kernels you built and installed yourself.")
                .build();
            for k in loose {
                let row = adw::ActionRow::builder().title(esc(release_of(k))).subtitle(esc(k)).build();
                let b = button("Add entry", None);
                let (a, k) = (self.clone(), k.clone());
                b.connect_clicked(move |_| a.add_entry_dialog(&k));
                row.add_suffix(&b);
                g.add(&row);
            }
            groups.push(g);
        }

        let settings = adw::PreferencesGroup::builder().title("Settings").build();
        let sw = adw::SwitchRow::builder()
            .title("Make newly installed kernels the default")
            .subtitle("UPDATEDEFAULT in /etc/sysconfig/kernel")
            .active(data.updatedefault)
            .build();
        let a = self.clone();
        sw.connect_active_notify(move |s| a.act("set_updatedefault", json!({"value": s.is_active()}), "Saved", false));
        settings.add(&sw);
        groups.push(settings);

        *self.state.borrow_mut() = data;
        self.set_installed_groups(groups);
    }

    fn entry_row(self: &Rc<Self>, e: &Entry, is_default: bool, is_running: bool) -> adw::ExpanderRow {
        let kernel = e.get("kernel").to_string();
        let rel = release_of(&kernel).to_string();
        let mut tags = vec![];
        if is_default {
            tags.push("default");
        }
        if is_running {
            tags.push("running");
        }
        tags.push(if e.packages.is_empty() { "custom build" } else { "package" });
        let title = if e.get("title").is_empty() { kernel.as_str() } else { e.get("title") };
        let row = adw::ExpanderRow::builder()
            .title(esc(title))
            .subtitle(esc(&format!("{rel}  ·  {}", tags.join(", "))))
            .build();
        let (icon, tip) = if is_default {
            ("starred-symbolic", "Default")
        } else if is_running {
            ("media-playback-start-symbolic", "Running")
        } else {
            ("application-x-executable-symbolic", "")
        };
        let img = gtk::Image::from_icon_name(icon);
        img.set_tooltip_text(Some(tip));
        row.add_prefix(&img);

        if !is_default {
            let b = button("Make default", Some("suggested-action"));
            let (a, k) = (self.clone(), kernel.clone());
            b.connect_clicked(move |_| a.act("set_default", json!({"kernel": k}), "Default kernel changed", false));
            row.add_suffix(&b);
        }

        let old_args = e.get("args").to_string();
        let args = adw::EntryRow::builder().title("Boot options").text(&old_args).show_apply_button(true).build();
        let (a, k) = (self.clone(), kernel.clone());
        args.connect_apply(move |r| a.apply_args(&k, &old_args, &r.text()));
        row.add_row(&args);

        let initrd = if e.get("initrd").is_empty() { "(no initramfs)" } else { e.get("initrd") };
        row.add_row(
            &adw::ActionRow::builder()
                .title("Files")
                .subtitle(esc(&format!("{kernel}\n{initrd}")))
                .subtitle_selectable(true)
                .build(),
        );
        if !e.packages.is_empty() {
            row.add_row(
                &adw::ActionRow::builder()
                    .title("Packages")
                    .subtitle(esc(&e.packages.join("\n")))
                    .subtitle_selectable(true)
                    .build(),
            );
        }

        let actions = adw::ActionRow::builder().title("Remove").build();
        if is_running {
            actions.set_subtitle("You can't remove the kernel you're running.");
        } else {
            if !e.packages.is_empty() {
                let ub = button("Uninstall packages", Some("destructive-action"));
                let (a, pkgs, rel2) = (self.clone(), e.packages.clone(), rel.clone());
                ub.connect_clicked(move |_| {
                    let pkgs = pkgs.clone();
                    a.confirm(
                        &format!("Uninstall {rel2}?"),
                        &format!("dnf will remove:\n{}", pkgs.join("\n")),
                        "Uninstall",
                        true,
                        move |a| a.act("dnf", json!({"op": "remove", "pkgs": pkgs}), "Kernel uninstalled", true),
                    );
                });
                actions.add_suffix(&ub);
            }
            let rb = button("Remove boot entry", None);
            let (a, k) = (self.clone(), kernel.clone());
            rb.connect_clicked(move |_| {
                let k = k.clone();
                a.confirm(
                    "Remove boot entry?",
                    &format!(
                        "The entry for {} will be removed from the boot menu. The kernel files stay in /boot, \
                         so you can add the entry back later.",
                        release_of(&k)
                    ),
                    "Remove",
                    true,
                    move |a| a.act("remove_entry", json!({"kernel": k}), "Entry removed", false),
                );
            });
            actions.add_suffix(&rb);
        }
        row.add_row(&actions);
        row
    }

    fn apply_args(self: &Rc<Self>, kernel: &str, old: &str, new: &str) {
        let old_t: Vec<&str> = old.split_whitespace().collect();
        let new_t: Vec<&str> = new.split_whitespace().collect();
        let key = |t: &str| t.split('=').next().unwrap_or("").to_string();
        let new_keys: HashSet<String> = new_t.iter().map(|t| key(t)).collect();
        let add: Vec<&str> = new_t.iter().copied().filter(|t| !old_t.contains(t)).collect();
        // A changed value (foo=1 -> foo=2) is an add; grubby replaces it.
        let remove: Vec<&str> = old_t
            .iter()
            .copied()
            .filter(|t| !new_t.contains(t) && !(t.contains('=') && new_keys.contains(&key(t))))
            .collect();
        if add.is_empty() && remove.is_empty() {
            self.toast("Nothing changed");
            return;
        }
        self.act(
            "set_args",
            json!({"kernel": kernel, "add": add.join(" "), "remove": remove.join(" ")}),
            "Boot options updated",
            false,
        );
    }

    fn add_entry_dialog(self: &Rc<Self>, kernel: &str) {
        let rel = release_of(kernel).to_string();
        let mut initrd = format!("/boot/initramfs-{rel}.img");
        if !self.state.borrow().initrds.contains(&initrd) {
            initrd.clear();
        }
        let d = adw::AlertDialog::new(
            Some(&format!("Add boot entry for {rel}")),
            Some("Boot options are copied from the current default entry."),
        );
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
        list.add_css_class("boxed-list");
        let title = adw::EntryRow::builder().title("Title").text(format!("Fedora Linux ({rel})")).build();
        list.append(&title);
        let initrd_text = if initrd.is_empty() {
            "None found. Generate one with dracut first, or it may not boot.".to_string()
        } else {
            initrd.clone()
        };
        list.append(&adw::ActionRow::builder().title("Initramfs").subtitle(esc(&initrd_text)).build());
        let make_def = adw::SwitchRow::builder().title("Make it the default").build();
        list.append(&make_def);
        d.set_extra_child(Some(&list));
        d.add_response("cancel", "Cancel");
        d.add_response("ok", "Add");
        d.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
        let (a, k) = (self.clone(), kernel.to_string());
        d.connect_response(None, move |_, r| {
            if r == "ok" {
                a.act(
                    "add_entry",
                    json!({"kernel": k, "initrd": initrd, "title": title.text().trim(),
                           "make_default": make_def.is_active()}),
                    "Boot entry added",
                    false,
                );
            }
        });
        d.present(Some(&self.window));
    }

    // ------------------------------------------------------------ download page

    fn build_available(self: &Rc<Self>, (rows, installed): Available) {
        if let Some(g) = self.avail_group.borrow_mut().take() {
            self.avail_page.remove(&g);
        }
        let group = adw::PreferencesGroup::builder()
            .title("Kernels in your enabled repositories")
            .description(
                "Stock Fedora kernels are hidden because they can't boot on Apple Silicon. \
                 Installing keeps your current kernels, up to installonly_limit in /etc/dnf/dnf.conf.",
            )
            .build();
        let mut avail_rows = vec![];
        for (name, evr, repo) in &rows {
            let row = adw::ActionRow::builder()
                .title(esc(&format!("{name} {evr}")))
                .subtitle(esc(&short_repo(repo)))
                .build();
            if installed.contains(&format!("{name} {evr}")) {
                let l = gtk::Label::new(Some("Installed"));
                l.add_css_class("dim-label");
                row.add_suffix(&l);
            } else {
                let b = button("Install", None);
                let pkg = format!("{name}-{}", evr.split_once(':').map_or(evr.as_str(), |(_, r)| r));
                let a = self.clone();
                b.connect_clicked(move |_| {
                    let pkg = pkg.clone();
                    a.confirm(
                        &format!("Install {pkg}?"),
                        "dnf will download and install this kernel.",
                        "Install",
                        false,
                        move |a| a.act("dnf", json!({"op": "install", "pkgs": [pkg]}), "Kernel installed", true),
                    );
                });
                row.add_suffix(&b);
            }
            group.add(&row);
            avail_rows.push((row, format!("{name} {evr} {repo}").to_lowercase()));
        }
        if rows.is_empty() {
            group.add(&adw::ActionRow::builder().title("Nothing found (dnf repoquery returned no kernels)").build());
        }
        self.avail_page.add(&group);
        *self.avail_group.borrow_mut() = Some(group);
        *self.avail_rows.borrow_mut() = avail_rows;
        self.apply_filter();
    }

    fn apply_filter(&self) {
        let q = self.search.text().to_lowercase();
        let words: Vec<&str> = q.split_whitespace().collect();
        for (row, hay) in self.avail_rows.borrow().iter() {
            row.set_visible(words.iter().all(|w| hay.contains(w)));
        }
    }
}
