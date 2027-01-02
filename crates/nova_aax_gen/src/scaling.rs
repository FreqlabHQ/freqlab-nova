//! The GUI scale factor: which of the SDK's GUI interfaces carries `UpdateScalingFactor`,
//! if one does (AAX SDK 2.10 and later; Pro Tools 2026.11 scales plug-in windows with it on
//! Windows).
//!
//! The interface is found by its method, not its name: the GUI interface
//! (`AAX_IACFEffectGUI`, or a `_V<n>` of it) that declares `UpdateScalingFactor` taking the
//! view container and a `float`, and whose interface ID (`IID_IAAXEffectGUIV<n>`) the SDK
//! defines. The bindings then alias it, and the build turns on `cfg(nova_aax_gui_scaling)`.

use std::collections::BTreeSet;

use crate::scan::{Class, MethodKind};

const GUI_CLASS: &str = "AAX_IACFEffectGUI";
const METHOD: &str = "UpdateScalingFactor";

/// The aliases the backend's GUI uses for the scaling interface: its vtable and its ID.
pub(crate) const VTBL_ALIAS: &str = "NovaScalingGuiVtbl";
pub(crate) const IID_ALIAS: &str = "NOVA_SCALING_GUI_IID";

/// What was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scaling {
    /// No GUI interface declares the method: an SDK before 2.10.
    Absent,
    /// The interface and its ID.
    Found { class: String, iid: String },
    /// An interface declares it, in a shape the backend doesn't implement (why).
    Unsupported(String),
}

pub(crate) fn find(classes: &[Class], uids: &BTreeSet<String>) -> Scaling {
    let Some(class) = classes.iter().find(|class| {
        class.name.starts_with(GUI_CLASS)
            && class.methods.iter().any(|method| method.name == METHOD)
    }) else {
        return Scaling::Absent;
    };
    let Some(method) = class.methods.iter().find(|method| method.name == METHOD) else {
        return Scaling::Absent;
    };
    let shape = method.kind == MethodKind::Pure
        && method.ret.base == "AAX_Result"
        && method.ret.indirections.is_empty()
        && method.params.len() == 2
        && method.params[0].ty.base == "IACFUnknown"
        && method.params[0].ty.indirections.len() == 1
        && method.params[1].ty.base == "float"
        && method.params[1].ty.indirections.is_empty();
    if !shape {
        return Scaling::Unsupported(format!(
            "{}::{METHOD} isn't (IACFUnknown*, float) -> AAX_Result",
            class.name
        ));
    }
    let version = class
        .name
        .strip_prefix(GUI_CLASS)
        .and_then(|rest| rest.strip_prefix("_V"))
        .unwrap_or("1");
    let iid = format!("IID_IAAXEffectGUIV{version}");
    if !uids.contains(&iid) {
        return Scaling::Unsupported(format!("{} has no {iid}", class.name));
    }
    Scaling::Found {
        class: class.name.clone(),
        iid,
    }
}

/// The aliases' Rust source for an interface that was found.
pub(crate) fn aliases(class: &str, iid: &str) -> String {
    format!(
        "/// The GUI interface that carries `{METHOD}`.\n\
         pub type {VTBL_ALIAS} = {class}Vtbl;\n\
         /// Its interface ID.\n\
         pub const {IID_ALIAS}: acfIID = {iid};\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::scan_header;

    fn found(source: &str, uids: &[&str]) -> Scaling {
        let header = scan_header("fixture.h", source).unwrap();
        let uids = uids.iter().map(|uid| (*uid).to_string()).collect();
        find(&header.classes, &uids)
    }

    const V2: &str = r#"
        class AAX_IACFEffectGUI : public IACFUnknown
        {
        public:
            virtual AAX_Result Draw ( AAX_Rect * inDrawRect ) = 0;
        };
        class AAX_IACFEffectGUI_V2 : public AAX_IACFEffectGUI
        {
        public:
            virtual AAX_Result SetControlHighlightInfo ( AAX_CParamID id, AAX_CBoolean on ) = 0;
        };
    "#;

    #[test]
    fn an_sdk_without_the_method_has_no_scaling() {
        assert_eq!(found(V2, &["IID_IAAXEffectGUIV2"]), Scaling::Absent);
    }

    #[test]
    fn the_interface_with_the_method_and_its_id_are_found() {
        let source = format!(
            "{V2}
            class AAX_IACFEffectGUI_V3 : public AAX_IACFEffectGUI_V2
            {{
            public:
                virtual AAX_Result UpdateScalingFactor ( IACFUnknown * inViewContainer, float inScale ) = 0;
            }};"
        );
        assert_eq!(
            found(&source, &["IID_IAAXEffectGUIV2", "IID_IAAXEffectGUIV3"]),
            Scaling::Found {
                class: "AAX_IACFEffectGUI_V3".into(),
                iid: "IID_IAAXEffectGUIV3".into(),
            }
        );
        assert!(matches!(
            found(&source, &["IID_IAAXEffectGUIV2"]),
            Scaling::Unsupported(why) if why.contains("IID_IAAXEffectGUIV3")
        ));
        let aliases = aliases("AAX_IACFEffectGUI_V3", "IID_IAAXEffectGUIV3");
        assert!(aliases.contains("pub type NovaScalingGuiVtbl = AAX_IACFEffectGUI_V3Vtbl;"));
        assert!(aliases.contains("pub const NOVA_SCALING_GUI_IID: acfIID = IID_IAAXEffectGUIV3;"));
    }

    #[test]
    fn a_method_of_another_shape_is_not_implemented() {
        let source = format!(
            "{V2}
            class AAX_IACFEffectGUI_V3 : public AAX_IACFEffectGUI_V2
            {{
            public:
                virtual AAX_Result UpdateScalingFactor ( double inScale ) = 0;
            }};"
        );
        assert!(matches!(
            found(&source, &["IID_IAAXEffectGUIV3"]),
            Scaling::Unsupported(_)
        ));
    }
}
