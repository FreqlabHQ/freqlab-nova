//! File dialogs for the page (`nova.dialog.*`): GTK's file chooser, kept above the host's
//! window, answering the plugin when the user is done.

use gtk::prelude::*;
use nova_webview::FileDialogRequest;
use nova_webview::remote::protocol::FromHelper;

use crate::link;

/// Shows dialog `id`; the paths go back to the plugin when it closes (none if cancelled).
/// `parent` is the floating editor's window; an embedded editor's dialog is kept above the
/// host's top-level window `host` instead.
pub(crate) fn show(
    id: u64,
    request: FileDialogRequest,
    parent: Option<&gtk::Window>,
    host: Option<gtk::gdk::Window>,
) {
    let action = if request.save {
        gtk::FileChooserAction::Save
    } else if request.directory {
        gtk::FileChooserAction::SelectFolder
    } else {
        gtk::FileChooserAction::Open
    };
    let dialog = gtk::FileChooserDialog::new(request.title.as_deref(), parent, action);
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button(
        if request.save { "Save" } else { "Open" },
        gtk::ResponseType::Accept,
    );
    dialog.set_default_response(gtk::ResponseType::Accept);
    dialog.set_select_multiple(request.multiple);
    if request.save {
        dialog.set_do_overwrite_confirmation(true);
        if let Some(name) = &request.file_name {
            dialog.set_current_name(name);
        }
    }
    if let Some(folder) = &request.start_dir {
        dialog.set_current_folder(folder);
    }
    for wanted in &request.filters {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(&wanted.name));
        for extension in &wanted.extensions {
            // Patterns are case-sensitive; files come in both.
            filter.add_pattern(&format!("*.{}", extension.to_lowercase()));
            filter.add_pattern(&format!("*.{}", extension.to_uppercase()));
        }
        dialog.add_filter(filter);
    }
    let answered = std::cell::Cell::new(false);
    dialog.connect_response(move |dialog, response| {
        // Closing the dialog below has it respond once more (`DeleteEvent`).
        if answered.replace(true) {
            return;
        }
        let paths = if response == gtk::ResponseType::Accept {
            dialog
                .filenames()
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect()
        } else {
            Vec::new()
        };
        link::send(&FromHelper::FileDialogResult { id, paths }, &[]);
        dialog.close();
    });
    dialog.realize();
    if let (None, Some(host), Some(window)) = (parent, host, dialog.window()) {
        window.set_transient_for(&host);
    }
    dialog.present();
}
