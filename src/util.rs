//! Validation, version comparison and small shell helpers shared by GUI and helper.

use std::cmp::Ordering;
use std::process::Command;

fn is_safe_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

pub fn valid_vmlinuz(p: &str) -> bool {
    p.strip_prefix("/boot/vmlinuz-").is_some_and(is_safe_name)
}

pub fn valid_initrd(p: &str) -> bool {
    p.strip_prefix("/boot/initramfs-")
        .and_then(|r| r.strip_suffix(".img"))
        .is_some_and(is_safe_name)
}

pub fn valid_pkg(p: &str) -> bool {
    p.starts_with("kernel") && is_safe_name(p)
}

/// Boot options / titles: no newlines, quotes or shell metacharacters.
pub fn valid_text(s: &str) -> bool {
    !s.chars().any(|c| "\n\r\"'`$\\;|&<>".contains(c))
}

pub fn release_of(kernel: &str) -> &str {
    kernel.rsplit_once("/vmlinuz-").map_or(kernel, |(_, r)| r)
}

pub fn running_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// rpm's version segment comparison (rpmvercmp), including `~` and `^`.
pub fn rpmvercmp(a: &str, b: &str) -> Ordering {
    use Ordering::*;
    if a == b {
        return Equal;
    }
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    let sep = |c: u8| !c.is_ascii_alphanumeric() && c != b'~' && c != b'^';
    loop {
        while a.first().is_some_and(|&c| sep(c)) {
            a = &a[1..];
        }
        while b.first().is_some_and(|&c| sep(c)) {
            b = &b[1..];
        }
        let (at, bt) = (a.first() == Some(&b'~'), b.first() == Some(&b'~'));
        if at || bt {
            if !at {
                return Greater;
            }
            if !bt {
                return Less;
            }
            a = &a[1..];
            b = &b[1..];
            continue;
        }
        let (ac, bc) = (a.first() == Some(&b'^'), b.first() == Some(&b'^'));
        if ac || bc {
            if a.is_empty() {
                return Less;
            }
            if b.is_empty() {
                return Greater;
            }
            if !ac {
                return Greater;
            }
            if !bc {
                return Less;
            }
            a = &a[1..];
            b = &b[1..];
            continue;
        }
        if a.is_empty() || b.is_empty() {
            break;
        }
        let num = a[0].is_ascii_digit();
        let seg_len = |s: &[u8]| {
            s.iter()
                .take_while(|c| if num { c.is_ascii_digit() } else { c.is_ascii_alphabetic() })
                .count()
        };
        let (la, lb) = (seg_len(a), seg_len(b));
        if lb == 0 {
            return if num { Greater } else { Less };
        }
        let (mut sa, mut sb) = (&a[..la], &b[..lb]);
        let ord = if num {
            while sa.len() > 1 && sa[0] == b'0' {
                sa = &sa[1..];
            }
            while sb.len() > 1 && sb[0] == b'0' {
                sb = &sb[1..];
            }
            sa.len().cmp(&sb.len()).then(sa.cmp(sb))
        } else {
            sa.cmp(sb)
        };
        if ord != Equal {
            return ord;
        }
        a = &a[la..];
        b = &b[lb..];
    }
    // Whichever version still has segments left is newer.
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Equal,
        (true, false) => Less,
        _ => Greater,
    }
}

/// Compare `[epoch:]version-release` strings.
pub fn cmp_evr(a: &str, b: &str) -> Ordering {
    fn split(s: &str) -> (u64, &str, &str) {
        let (e, vr) = s.split_once(':').unwrap_or(("0", s));
        let (v, r) = vr.rsplit_once('-').unwrap_or((vr, ""));
        (e.parse().unwrap_or(0), v, r)
    }
    let (ea, va, ra) = split(a);
    let (eb, vb, rb) = split(b);
    ea.cmp(&eb).then_with(|| rpmvercmp(va, vb)).then_with(|| rpmvercmp(ra, rb))
}

/// copr:copr.fedorainfracloud.org:lacamar:fairydust-kernel -> copr lacamar/fairydust-kernel
pub fn short_repo(repo: &str) -> String {
    let parts: Vec<&str> = repo.split(':').collect();
    if parts.len() >= 4 && parts[0] == "copr" {
        let owner = parts[parts.len() - 2].replace("group_", "@");
        return format!("copr {}/{}", owner, parts[parts.len() - 1]);
    }
    repo.to_string()
}

/// Run a command and return its stdout ("" on any failure).
pub fn sh(argv: &[&str]) -> String {
    Command::new(argv[0])
        .args(&argv[1..])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Installed rpm packages that make up kernel `release`; empty for a custom build.
pub fn owner_packages(release: &str) -> Vec<String> {
    let path = format!("/lib/modules/{release}/vmlinuz");
    let out = sh(&["rpm", "-qf", "--qf", "%{NAME} %{VERSION}-%{RELEASE}\n", &path]);
    let Some((name, vr)) = out.lines().next().and_then(|l| l.split_once(' ')) else {
        return vec![];
    };
    if out.contains("not owned") || out.contains("No such file") {
        return vec![];
    }
    let base = name.strip_suffix("-core").unwrap_or(name);
    let mut pkgs: Vec<String> = sh(&["rpm", "-qa", "--qf", "%{NAME} %{VERSION}-%{RELEASE} %{NVRA}\n"])
        .lines()
        .filter_map(|l| {
            let mut it = l.split(' ');
            let (n, v, nvra) = (it.next()?, it.next()?, it.next()?);
            let same_kernel = n == base || n.starts_with(&format!("{base}-"));
            (v == vr && same_kernel && !n.ends_with("-devel")).then(|| nvra.to_string())
        })
        .collect();
    pkgs.sort();
    pkgs
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering::*;

    #[test]
    fn versions() {
        assert_eq!(cmp_evr("7.3.10-901.fairydust.fc45", "7.3.9-400.asahi.fc45"), Greater);
        assert_eq!(cmp_evr("7.3.8-911.fairydust.fc45", "7.3.8-909.fairydust.fc45"), Greater);
        assert_eq!(cmp_evr("1.0~rc1-1", "1.0-1"), Less);
        assert_eq!(cmp_evr("1.0-1", "1.0-1"), Equal);
        assert_eq!(cmp_evr("1:1.0-1", "2.0-1"), Greater);
        assert_eq!(rpmvercmp("1.0a", "1.0"), Greater);
    }

    #[test]
    fn validation() {
        assert!(valid_vmlinuz("/boot/vmlinuz-7.3.8-fairydust+"));
        assert!(!valid_vmlinuz("/boot/vmlinuz-../../etc/passwd"));
        assert!(valid_initrd("/boot/initramfs-7.3.8-fairydust-sep.img"));
        assert!(!valid_pkg("bash"));
        assert!(valid_pkg("kernel-16k-core-7.3.9-400.asahi.fc45.aarch64"));
        assert!(!valid_text("quiet; rm -rf /"));
        assert!(valid_text("ro rootflags=subvol=root quiet"));
        assert_eq!(short_repo("copr:copr.fedorainfracloud.org:group_asahi:kernel"), "copr @asahi/kernel");
    }
}
