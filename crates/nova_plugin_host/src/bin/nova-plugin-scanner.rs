//! The helper process hosts start, so a plugin that crashes or hangs can't take the host
//! down: `nova-plugin-scanner --nova-scan-plugin <file> --out <result.json>
//! [--instantiate]` scans one plugin file for `OutOfProcessScanner`, and
//! `--nova-host-plugin` serves one plugin to `RemotePlugin`.

#[expect(
    clippy::print_stderr,
    reason = "a program run by hand only by mistake: its usage goes to standard error"
)]
fn main() {
    let code = nova_plugin_host::helper_main().unwrap_or_else(|| {
        eprintln!(
            "usage: nova-plugin-scanner {} <plugin file> --out <result.json> [--instantiate]",
            nova_plugin_host::SCAN_ARG
        );
        2
    });
    std::process::exit(code);
}
