//! What the commands print about their own steps.

/// A heading between the parts of a command's output.
pub(crate) fn print_section(title: &str) {
    println!();
    println!("== {title} ==");
    println!();
}

/// One line about what an operation did. How a task ended (`ok`, `FAIL`, `skip`,
/// `blocked`) is `nova_workflow`'s line to print, so these stay details and one task
/// can't appear to have several results.
pub(crate) fn print_detail(text: &str) {
    println!("  {text}");
}

/// A problem that doesn't stop the operation, on stderr.
pub(crate) fn print_warning(text: &str) {
    eprintln!("  warning: {text}");
}
