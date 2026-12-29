//! Privileged helper (`kernel-manager --helper`, started through pkexec).
//!
//! Protocol, one JSON object per line:
//!   in:  {"id": n, "cmd": "...", "args": {...}}
//!   out: {"id": n, "log": "text"}                      (streamed output)
//!        {"id": n, "done": true, "rc": 0, "data": ...}  (final answer)
//!        {"id": n, "done": true, "rc": 1, "error": "why it was refused"}

use crate::util::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

const SYSCONFIG: &str = "/etc/sysconfig/kernel";

type Res = Result<(i32, Value), String>;

fn send(v: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn log(id: u64, s: &str) {
    send(&json!({"id": id, "log": s}));
}

fn quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=+:@,".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn command(argv: &[String]) -> Command {
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C.UTF-8")
        .env("TERM", "dumb")
        .stdin(Stdio::null());
    c
}

/// Run a command. Non-streamed: returns stdout, logs stderr.
/// Streamed: every output line goes to the log as it arrives.
fn run(id: u64, argv: &[String], stream: bool) -> Result<(i32, String), String> {
    log(id, &format!("$ {}", argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")));
    if !stream {
        let out = command(argv).output().map_err(|e| format!("{}: {e}", argv[0]))?;
        let err = String::from_utf8_lossy(&out.stderr);
        if !err.trim().is_empty() {
            log(id, err.trim_end());
        }
        return Ok((out.status.code().unwrap_or(1), String::from_utf8_lossy(&out.stdout).into_owned()));
    }
    let mut child = command(argv)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    let stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            log(id, &line);
        }
    });
    for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
        log(id, &line);
    }
    let _ = err_thread.join();
    let code = child.wait().map_err(|e| e.to_string())?.code().unwrap_or(1);
    Ok((code, String::new()))
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn parse_grubby(text: &str) -> Vec<Value> {
    let mut entries: Vec<serde_json::Map<String, Value>> = vec![];
    for line in text.lines() {
        let Some((key, val)) = line.split_once('=') else { continue };
        let mut val = val.trim();
        if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
            val = &val[1..val.len() - 1];
        }
        if key == "index" {
            entries.push(Default::default());
        }
        if let Some(cur) = entries.last_mut() {
            cur.insert(key.to_string(), Value::String(val.to_string()));
        }
    }
    entries.into_iter().map(Value::Object).collect()
}

fn read_updatedefault() -> bool {
    std::fs::read_to_string(SYSCONFIG)
        .ok()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.trim().strip_prefix("UPDATEDEFAULT=").map(|v| v.trim().eq_ignore_ascii_case("yes")))
        })
        .unwrap_or(true)
}

fn glob_boot(prefix: &str, valid: fn(&str) -> bool) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir("/boot")
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| format!("/boot/{}", e.file_name().to_string_lossy()))
                .filter(|p| p.starts_with(prefix) && valid(p))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn arg<'a>(a: &'a Value, key: &str) -> &'a str {
    a.get(key).and_then(Value::as_str).unwrap_or("")
}

fn need_kernel(a: &Value) -> Result<String, String> {
    let k = arg(a, "kernel");
    if !valid_vmlinuz(k) || !std::path::Path::new(k).exists() {
        return Err(format!("Invalid kernel path: {k:?}"));
    }
    Ok(k.to_string())
}

fn check_not_running(kernel: &str) -> Result<(), String> {
    if kernel == format!("/boot/vmlinuz-{}", running_release()) {
        return Err("That is the kernel you are running right now.".into());
    }
    Ok(())
}

fn cmd_list(id: u64, _a: &Value) -> Res {
    let (rc, out) = run(id, &s(&["grubby", "--info=ALL"]), false)?;
    let entries = if rc == 0 { parse_grubby(&out) } else { vec![] };
    let (rc2, idx) = run(id, &s(&["grubby", "--default-index"]), false)?;
    Ok((
        rc,
        json!({
            "entries": entries,
            "default_index": if rc2 == 0 { idx.trim().to_string() } else { String::new() },
            "kernels": glob_boot("/boot/vmlinuz-", valid_vmlinuz),
            "initrds": glob_boot("/boot/initramfs-", valid_initrd),
            "updatedefault": read_updatedefault(),
            "running": running_release(),
        }),
    ))
}

fn cmd_set_default(id: u64, a: &Value) -> Res {
    let k = need_kernel(a)?;
    Ok((run(id, &[ "grubby".into(), format!("--set-default={k}")], false)?.0, Value::Null))
}

fn cmd_set_args(id: u64, a: &Value) -> Res {
    let k = need_kernel(a)?;
    let (add, remove) = (arg(a, "add"), arg(a, "remove"));
    if !valid_text(add) || !valid_text(remove) {
        return Err("Boot options contain characters that are not allowed.".into());
    }
    let mut argv = vec!["grubby".to_string(), format!("--update-kernel={k}")];
    if !add.is_empty() {
        argv.push(format!("--args={add}"));
    }
    if !remove.is_empty() {
        argv.push(format!("--remove-args={remove}"));
    }
    if argv.len() == 2 {
        return Ok((0, Value::Null));
    }
    Ok((run(id, &argv, false)?.0, Value::Null))
}

fn cmd_remove_entry(id: u64, a: &Value) -> Res {
    let k = need_kernel(a)?;
    check_not_running(&k)?;
    Ok((run(id, &["grubby".into(), format!("--remove-kernel={k}")], false)?.0, Value::Null))
}

fn cmd_add_entry(id: u64, a: &Value) -> Res {
    let k = need_kernel(a)?;
    let title = arg(a, "title");
    if title.trim().is_empty() || !valid_text(title) {
        return Err("Invalid title.".into());
    }
    let mut argv = vec![
        "grubby".to_string(),
        format!("--add-kernel={k}"),
        format!("--title={title}"),
        "--copy-default".into(),
    ];
    let initrd = arg(a, "initrd");
    if !initrd.is_empty() {
        if !valid_initrd(initrd) || !std::path::Path::new(initrd).exists() {
            return Err("Invalid initramfs path.".into());
        }
        argv.push(format!("--initrd={initrd}"));
    }
    if a.get("make_default").and_then(Value::as_bool).unwrap_or(false) {
        argv.push("--make-default".into());
    }
    Ok((run(id, &argv, false)?.0, Value::Null))
}

fn cmd_dnf(id: u64, a: &Value) -> Res {
    let op = arg(a, "op");
    let pkgs: Vec<&str> = a
        .get("pkgs")
        .and_then(Value::as_array)
        .map(|v| v.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !matches!(op, "install" | "remove") || pkgs.is_empty() {
        return Err("Invalid package operation.".into());
    }
    if let Some(p) = pkgs.iter().find(|p| !valid_pkg(p)) {
        return Err(format!("Not a kernel package: {p:?}"));
    }
    if op == "remove" {
        // running 7.3.9-400.asahi.fc45.aarch64+16k -> protect "7.3.9-400.asahi.fc45"
        let rel = running_release();
        let vr = rel.split(".aarch64").next().unwrap_or("").split(".x86_64").next().unwrap_or("");
        if let Some(p) = pkgs.iter().find(|p| !vr.is_empty() && p.contains(vr)) {
            return Err(format!("{p} belongs to the running kernel."));
        }
    }
    let mut argv = s(&["dnf", op, "-y"]);
    argv.extend(pkgs.iter().map(|p| p.to_string()));
    Ok((run(id, &argv, true)?.0, Value::Null))
}

fn cmd_set_updatedefault(id: u64, a: &Value) -> Res {
    let val = if a.get("value").and_then(Value::as_bool).unwrap_or(true) { "yes" } else { "no" };
    let text = std::fs::read_to_string(SYSCONFIG).unwrap_or_default();
    let mut found = false;
    let mut lines: Vec<String> = text
        .lines()
        .map(|l| {
            if l.trim().starts_with("UPDATEDEFAULT=") {
                found = true;
                format!("UPDATEDEFAULT={val}")
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        lines.push(format!("UPDATEDEFAULT={val}"));
    }
    let tmp = format!("{SYSCONFIG}.tmp");
    std::fs::write(&tmp, lines.join("\n") + "\n").map_err(|e| e.to_string())?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, SYSCONFIG).map_err(|e| e.to_string())?;
    log(id, &format!("Set UPDATEDEFAULT={val} in {SYSCONFIG}"));
    Ok((0, Value::Null))
}

pub fn main() {
    send(&json!({"ready": true}));
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(req) = serde_json::from_str::<Value>(&line) else { continue };
        let id = req.get("id").and_then(Value::as_u64).unwrap_or(0);
        let args = req.get("args").cloned().unwrap_or(Value::Null);
        let f: fn(u64, &Value) -> Res = match req.get("cmd").and_then(Value::as_str) {
            Some("list") => cmd_list,
            Some("set_default") => cmd_set_default,
            Some("set_args") => cmd_set_args,
            Some("remove_entry") => cmd_remove_entry,
            Some("add_entry") => cmd_add_entry,
            Some("dnf") => cmd_dnf,
            Some("set_updatedefault") => cmd_set_updatedefault,
            _ => {
                send(&json!({"id": id, "done": true, "rc": 1, "error": "Unknown command."}));
                continue;
            }
        };
        match f(id, &args) {
            Ok((rc, data)) => send(&json!({"id": id, "done": true, "rc": rc, "data": data})),
            Err(e) => send(&json!({"id": id, "done": true, "rc": 1, "error": e})),
        }
    }
}
