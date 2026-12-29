//! Kernel Manager: pick, install and tweak kernels on Fedora Asahi Remix.
//!
//! The GUI runs as the normal user. Root work is done by this same binary
//! started once as `pkexec kernel-manager --helper`, which speaks JSON lines
//! over stdin/stdout and only accepts a fixed, validated set of commands.

mod helper;
mod ui;
mod util;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--helper") {
        helper::main();
    } else {
        ui::run();
    }
}
