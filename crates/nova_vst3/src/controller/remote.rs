//! `IXmlRepresentationController`: the plugin's remote-control pages as the XML
//! representation Cubase and Nuendo read for their Quick Controls and remote devices
//! (SDK `ivstrepresentation.h`, DTD "VST Remote 1.1").

use std::fmt::Write as _;

use nova_plugin_api::{CurrentRemoteControlsPage, PARAM_ID_MASK, RemoteControlsPage};
use vst3::Steinberg::Vst::{IXmlRepresentationControllerTrait, RepresentationInfo};
use vst3::Steinberg::{IBStream, kInvalidArgument, kResultFalse, kResultTrue, tresult};

use super::ControllerObject;
use crate::guard;
use crate::params::ParamTable;

/// What the host asks for and the plugin it asks about.
pub(crate) struct Request<'a> {
    pub(crate) name: &'a str,
    pub(crate) vendor: &'a str,
    pub(crate) version: &'a str,
    pub(crate) host: &'a str,
    pub(crate) class_id: &'a str,
    pub(crate) plugin_name: &'a str,
    pub(crate) plugin_vendor: &'a str,
}

/// Whether a representation of eight-control pages fits the remote `name` asks for: the
/// SDK's generic and Quick Controls names with eight cells, or generic with no count.
pub(crate) fn fits_eight_cells(name: &str) -> bool {
    matches!(
        name,
        "Generic" | "Generic 8 Cells" | "Quick Controls 8 Cells"
    )
}

/// The representation: one page per remote-control page, one cell per slot, a knob (or a
/// switch, for two values) per parameter. `None` when no page has a parameter the table
/// lists.
pub(crate) fn representation_xml(
    request: &Request<'_>,
    pages: &[CurrentRemoteControlsPage],
    table: &ParamTable,
) -> Option<String> {
    let mut xml = String::new();
    let mut controls = 0;
    for page in pages {
        let _ = writeln!(xml, "\t\t<page name=\"{}\">", escape(&page.name));
        for &id in &page.params {
            let param = (id != RemoteControlsPage::EMPTY_SLOT)
                .then(|| table.get(id & PARAM_ID_MASK))
                .flatten();
            let Some(param) = param else {
                xml.push_str("\t\t\t<cell></cell>\n");
                continue;
            };
            controls += 1;
            let kind = if param.step_count == 1 {
                "switch"
            } else {
                "knob"
            };
            let _ = writeln!(
                xml,
                "\t\t\t<cell>\n\t\t\t\t<layer type=\"{kind}\" parameterID=\"{}\">\n\
                 \t\t\t\t\t<titleDisplay>\n\t\t\t\t\t\t<name>{}</name>",
                param.id,
                escape(&param.title)
            );
            if param.short_title != param.title && !param.short_title.is_empty() {
                let _ = writeln!(
                    xml,
                    "\t\t\t\t\t\t<name>{}</name>",
                    escape(&param.short_title)
                );
            }
            xml.push_str("\t\t\t\t\t</titleDisplay>\n\t\t\t\t</layer>\n\t\t\t</cell>\n");
        }
        xml.push_str("\t\t</page>\n");
    }
    if controls == 0 {
        return None;
    }
    let host = if request.host.is_empty() {
        String::new()
    } else {
        format!(" host=\"{}\"", escape(request.host))
    };
    Some(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE vstXML PUBLIC \"-//Steinberg//DTD VST Remote 1.1//EN\" \
         \"http://dtd.steinberg.net/VST-Remote-1.1.dtd\">\n\
         <vstXML version=\"1.0\">\n\
         \t<plugin classID=\"{}\" name=\"{}\" vendor=\"{}\"/>\n\
         \t<representation name=\"{}\" vendor=\"{}\" version=\"{}\"{host}>\n\
         {xml}\t</representation>\n\
         </vstXML>\n",
        request.class_id,
        escape(request.plugin_name),
        escape(request.plugin_vendor),
        escape(request.name),
        escape(request.vendor),
        escape(request.version),
    ))
}

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// A `char8[64]` field of the host's request, up to its NUL.
fn field(bytes: &[std::ffi::c_char; 64]) -> String {
    let bytes = bytes.map(|byte| byte as u8);
    let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(64);
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

impl<const O: u8> IXmlRepresentationControllerTrait for ControllerObject<O> {
    unsafe fn getXmlRepresentationStream(
        &self,
        info: *mut RepresentationInfo,
        stream: *mut IBStream,
    ) -> tresult {
        guard(
            "vst3 IXmlRepresentationController::getXmlRepresentationStream",
            kResultFalse,
            || {
                // SAFETY: the host's request for the call, or null.
                let Some(info) = (unsafe { info.as_ref() }) else {
                    return kInvalidArgument;
                };
                let name = field(&info.name);
                if !fits_eight_cells(&name) {
                    return kResultFalse;
                }
                let Some(instance) = self.instance() else {
                    return kResultFalse;
                };
                let (Some(pages), Some(descriptor)) = (
                    instance.caps.remote_controls.as_ref(),
                    instance.entry.descriptor(instance.plugin_index),
                ) else {
                    return kResultFalse;
                };
                let Some(vst3) = descriptor.vst3.as_ref() else {
                    return kResultFalse;
                };
                let (vendor, version, host) =
                    (field(&info.vendor), field(&info.version), field(&info.host));
                let class_id = nova_format_runtime::vst3_class_id_string(vst3.component_id);
                let request = Request {
                    name: &name,
                    vendor: &vendor,
                    version: &version,
                    host: &host,
                    class_id: &class_id,
                    plugin_name: descriptor.name,
                    plugin_vendor: descriptor.vendor,
                };
                let Some(xml) =
                    representation_xml(&request, &pages.current_pages(), &instance.table())
                else {
                    return kResultFalse;
                };
                // SAFETY: the host's stream for the call, or null.
                if unsafe { crate::stream::write_stream(stream, xml.as_bytes()) } {
                    kResultTrue
                } else {
                    kResultFalse
                }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::tests::{Params, info, plain_table};

    fn table() -> ParamTable {
        plain_table(&Params(vec![
            info(1, "Gain", "", -60.0, 12.0, false),
            info(2, "Bypass", "", 0.0, 1.0, true),
        ]))
    }

    fn request() -> Request<'static> {
        Request {
            name: "Quick Controls 8 Cells",
            vendor: "Steinberg",
            version: "1.0",
            host: "",
            class_id: "00112233445566778899AABBCCDDEEFF",
            plugin_name: "Tone & Co",
            plugin_vendor: "Freqlab",
        }
    }

    #[test]
    fn eight_cell_remotes_get_the_pages() {
        assert!(fits_eight_cells("Generic 8 Cells"));
        assert!(fits_eight_cells("Quick Controls 8 Cells"));
        assert!(fits_eight_cells("Generic"));
        assert!(!fits_eight_cells("Generic 4 Cells"));
        assert!(!fits_eight_cells("O2"));
    }

    #[test]
    fn each_page_is_a_page_of_eight_cells_with_the_parameters_titles() {
        let table = table();
        let mut slots = [RemoteControlsPage::EMPTY_SLOT; 8];
        slots[0] = 1;
        slots[2] = 2;
        let pages = [CurrentRemoteControlsPage {
            section: String::new(),
            id: 1,
            name: "Main <1>".into(),
            params: slots,
        }];
        let xml = representation_xml(&request(), &pages, &table).unwrap();
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE vstXML"));
        assert!(xml.contains(
            "<plugin classID=\"00112233445566778899AABBCCDDEEFF\" name=\"Tone &amp; Co\" \
             vendor=\"Freqlab\"/>"
        ));
        assert!(xml.contains(
            "<representation name=\"Quick Controls 8 Cells\" vendor=\"Steinberg\" \
             version=\"1.0\">"
        ));
        assert!(xml.contains("<page name=\"Main &lt;1&gt;\">"));
        assert_eq!(xml.matches("<cell>").count(), 8);
        assert_eq!(xml.matches("<cell></cell>").count(), 6);
        assert!(xml.contains("<layer type=\"knob\" parameterID=\"1\">"));
        assert!(xml.contains("<name>Gain</name>"));
        assert!(xml.contains("<layer type=\"switch\" parameterID=\"2\">"));
        assert!(xml.ends_with("\t</representation>\n</vstXML>\n"));
    }

    #[test]
    fn pages_with_no_known_parameter_are_no_representation() {
        let table = table();
        let mut slots = [RemoteControlsPage::EMPTY_SLOT; 8];
        slots[0] = 99;
        let pages = [CurrentRemoteControlsPage {
            section: String::new(),
            id: 1,
            name: "Page".into(),
            params: slots,
        }];
        assert_eq!(representation_xml(&request(), &pages, &table), None);
    }

    #[test]
    fn a_requests_fields_end_at_their_nul() {
        let mut bytes = [0 as std::ffi::c_char; 64];
        for (slot, byte) in bytes.iter_mut().zip(b"Generic 8 Cells") {
            *slot = *byte as std::ffi::c_char;
        }
        assert_eq!(field(&bytes), "Generic 8 Cells");
        assert_eq!(field(&[b'x' as std::ffi::c_char; 64]).len(), 64);
    }
}
