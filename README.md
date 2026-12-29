# Kernel Manager

A small GTK 4 / libadwaita app for choosing, downloading and configuring Linux
kernels on **Fedora Asahi Remix** (it also works on regular Fedora).

## Features

**Installed**
- Lists every boot entry, marking the default, the running kernel, and whether
  it came from a package or is a custom build.
- Make any entry the default.
- Edit boot options; only what you added or removed is changed (via `grubby`).
- Uninstall packaged kernels with `dnf`, or remove a boot entry from the menu.
- Kernels in `/boot` with no boot entry (e.g. ones you built and
  `make install`ed) get an **Add entry** button that copies the boot options
  from the default entry and picks up the matching initramfs.
- Toggle whether newly installed kernels become the default
  (`UPDATEDEFAULT` in `/etc/sysconfig/kernel`).

**Download**
- Lists every `kernel-16k` / `kernel` version in your enabled repositories
  (e.g. the Asahi and fairydust COPRs), newest first, with a filter box and an
  Install button.
- Stock Fedora kernels from `fedora` / `updates` are hidden: they lack Apple
  Silicon support and won't boot on Asahi.

A command log (terminal button in the header) shows every command run and
`dnf`'s live output.

## Install

```bash
git clone https://github.com/benjimonjo/kernel-manager
cd kernel-manager
./install.sh
```

The script installs any missing build tools (`cargo`, `gtk4-devel`,
`libadwaita-devel`, …) with `dnf`, builds a release binary, and installs:

| File | Purpose |
|---|---|
| `/usr/local/bin/kernel-manager` | the program |
| `/usr/local/share/applications/io.github.local.KernelManager.desktop` | app menu entry |
| `/usr/local/share/icons/hicolor/scalable/apps/io.github.local.KernelManager.svg` | icon |
| `/usr/share/polkit-1/actions/io.github.local.KernelManager.policy` | named password prompt |

Remove it all with `./install.sh --uninstall`.

## How it works

The window runs as your normal user. Anything that needs root is done by the
same binary started once per launch as `pkexec kernel-manager --helper`, so you
get a single password prompt. The helper talks JSON lines over stdin/stdout and
only accepts a fixed set of commands with validated arguments:

- kernel and initramfs paths must be plain files directly in `/boot`
- packages must be named `kernel*`
- boot options can't contain quotes, newlines or shell metacharacters
- it refuses to uninstall or remove the entry of the kernel you're running

## Development

```bash
cargo run            # needs gtk4-devel and libadwaita-devel
cargo test
```

Set `KM_HELPER_CMD` to run the UI against a different helper (for example a
fake one) without root.
