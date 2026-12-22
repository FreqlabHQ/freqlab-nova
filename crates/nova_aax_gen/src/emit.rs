//! Rust source for the scanned interfaces: one `#[repr(C)]` vtable struct per class (its
//! inherited slots first, flattened, so a pointer to a derived vtable is also one to each
//! base's), an object struct holding the vtable pointer, and the UIDs as constants.
//!
//! Classes with a virtual destructor are plain C++ classes, not COM interfaces, and their
//! vtables follow the target's C++ ABI ([`CxxAbi`]).

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use crate::scan::{CType, Class, MethodKind, Uid};
use crate::{CxxAbi, GenError};

/// One vtable slot.
struct Slot {
    field: String,
    params: Vec<String>,
    ret: Option<String>,
}

/// Rust spelling of a C type, in a position where `void` alone means "nothing".
fn rust_type(ty: &CType) -> String {
    let base = match ty.base.as_str() {
        "void" => "::core::ffi::c_void".to_string(),
        "bool" => "bool".to_string(),
        "char" => "::core::ffi::c_char".to_string(),
        "signed char" => "i8".to_string(),
        "unsigned char" => "u8".to_string(),
        "short" => "::core::ffi::c_short".to_string(),
        "unsigned short" => "::core::ffi::c_ushort".to_string(),
        "int" => "::core::ffi::c_int".to_string(),
        "unsigned" | "unsigned int" => "::core::ffi::c_uint".to_string(),
        "long" => "::core::ffi::c_long".to_string(),
        "unsigned long" => "::core::ffi::c_ulong".to_string(),
        "long long" => "::core::ffi::c_longlong".to_string(),
        "unsigned long long" => "::core::ffi::c_ulonglong".to_string(),
        "float" => "f32".to_string(),
        "double" => "f64".to_string(),
        "int8_t" => "i8".to_string(),
        "int16_t" => "i16".to_string(),
        "int32_t" => "i32".to_string(),
        "int64_t" => "i64".to_string(),
        "uint8_t" => "u8".to_string(),
        "uint16_t" => "u16".to_string(),
        "uint32_t" => "u32".to_string(),
        "uint64_t" => "u64".to_string(),
        "size_t" => "usize".to_string(),
        "intptr_t" => "isize".to_string(),
        "uintptr_t" => "usize".to_string(),
        // A nested type (`Outer::Inner`) is `Outer_Inner` in bindgen's output.
        other if other.contains("::") => other.replace("::", "_"),
        other => other.to_string(),
    };
    let mut spelled = base;
    for indirection in &ty.indirections {
        spelled = if indirection.to_const {
            format!("*const {spelled}")
        } else {
            format!("*mut {spelled}")
        };
    }
    spelled
}

/// Field names: the method's name, `~Class` as the destructor slots, `operator=` as
/// `operator_assign`. Overloads get `_0`, `_1`... in declaration order, whatever slot the
/// ABI gives them, so code naming a slot means the same overload on every target.
fn field_name(name: &str) -> String {
    match name {
        "operator=" => "operator_assign".to_string(),
        _ => name.to_string(),
    }
}

fn class_slots(class: &Class, abi: CxxAbi) -> Vec<Slot> {
    let mut overloads: HashMap<&str, usize> = HashMap::new();
    for method in &class.methods {
        *overloads.entry(method.name.as_str()).or_default() += 1;
    }
    let mut seen: HashMap<&str, usize> = HashMap::new();
    // (declaration name, slot) in declaration order.
    let mut declared: Vec<(&str, Slot)> = Vec::new();
    for method in &class.methods {
        match method.kind {
            MethodKind::Destructor => match abi {
                // The complete-object and the deleting destructor.
                CxxAbi::Itanium => {
                    for field in ["destructor_complete", "destructor_deleting"] {
                        declared.push((
                            method.name.as_str(),
                            Slot {
                                field: field.to_string(),
                                params: Vec::new(),
                                ret: None,
                            },
                        ));
                    }
                }
                // One scalar deleting destructor taking the delete flags.
                CxxAbi::Msvc => declared.push((
                    method.name.as_str(),
                    Slot {
                        field: "destructor_scalar_deleting".to_string(),
                        params: vec!["flags: ::core::ffi::c_uint".to_string()],
                        ret: Some("*mut ::core::ffi::c_void".to_string()),
                    },
                )),
            },
            MethodKind::Defined => {
                unreachable!("the scanner refuses a class with pure and defined virtual methods")
            }
            MethodKind::Pure => {
                let index = seen.entry(method.name.as_str()).or_default();
                let field = if overloads[method.name.as_str()] > 1 {
                    format!("{}_{}", field_name(&method.name), *index)
                } else {
                    field_name(&method.name)
                };
                *index += 1;
                let params = method
                    .params
                    .iter()
                    .enumerate()
                    .map(|(position, param)| {
                        let name = param
                            .name
                            .clone()
                            .unwrap_or_else(|| format!("arg{position}"));
                        format!("{name}: {}", rust_type(&param.ty))
                    })
                    .collect();
                let ret = (!method.ret.is_void()).then(|| rust_type(&method.ret));
                declared.push((method.name.as_str(), Slot { field, params, ret }));
            }
        }
    }
    if abi == CxxAbi::Itanium {
        return declared.into_iter().map(|(_, slot)| slot).collect();
    }
    // MSVC places a group of overloaded virtual functions at the position of the first
    // one declared, in reverse declaration order, in any class: an interface that gains
    // an overload is laid out as the compiler lays it out.
    let mut groups: Vec<(&str, Vec<Slot>)> = Vec::new();
    for (name, slot) in declared {
        match groups.iter_mut().find(|(group, _)| *group == name) {
            Some((_, slots)) => slots.push(slot),
            None => groups.push((name, vec![slot])),
        }
    }
    groups
        .into_iter()
        .flat_map(|(_, slots)| slots.into_iter().rev())
        .collect()
}

/// All slots of `class`, its bases' first.
fn flattened_slots(
    name: &str,
    classes: &HashMap<String, &Class>,
    abi: CxxAbi,
    depth: usize,
) -> Result<Vec<Slot>, GenError> {
    if depth > 32 {
        return Err(GenError::scan(format!(
            "{name}: the base class chain doesn't end"
        )));
    }
    let class = classes
        .get(name)
        .ok_or_else(|| GenError::scan(format!("base class {name} wasn't found in the SDK")))?;
    let mut slots = match &class.base {
        Some(base) => flattened_slots(base, classes, abi, depth + 1)?,
        None => Vec::new(),
    };
    slots.extend(class_slots(class, abi));
    Ok(slots)
}

/// The Rust source for `classes`, `uids` and the opaque `forward` classes.
pub(crate) fn interfaces(
    classes: &[Class],
    forward: &BTreeSet<String>,
    uids: &[Uid],
    abi: CxxAbi,
) -> Result<String, GenError> {
    let by_name: HashMap<String, &Class> = classes
        .iter()
        .map(|class| (class.name.clone(), class))
        .collect();
    let mut out = String::new();
    for class in classes {
        let slots = flattened_slots(&class.name, &by_name, abi, 0)?;
        let vtable = format!("{}Vtbl", class.name);
        let _ = writeln!(out, "#[repr(C)]");
        let _ = writeln!(out, "pub struct {vtable} {{");
        for slot in &slots {
            let mut params = vec!["this: *mut ::core::ffi::c_void".to_string()];
            params.extend(slot.params.iter().cloned());
            let ret = slot
                .ret
                .as_ref()
                .map(|ret| format!(" -> {ret}"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "    pub {}: unsafe extern \"system\" fn({}){ret},",
                slot.field,
                params.join(", ")
            );
        }
        let _ = writeln!(out, "}}");
        let _ = writeln!(out, "#[repr(C)]");
        let _ = writeln!(out, "pub struct {} {{", class.name);
        let _ = writeln!(out, "    pub vtbl: *const {vtable},");
        let _ = writeln!(out, "}}");
        let base = class
            .base
            .as_deref()
            .map_or("::core::option::Option::None".to_string(), |base| {
                format!("::core::option::Option::Some({base:?})")
            });
        let _ = writeln!(
            out,
            "impl {} {{\n    /// The base class this one extends, as the SDK declares it.\n    pub const BASE: ::core::option::Option<&'static str> = {base};\n    /// Slots in the vtable, inherited ones included.\n    pub const SLOTS: usize = {};\n}}",
            class.name,
            slots.len()
        );
    }
    for name in forward {
        if by_name.contains_key(name) {
            continue;
        }
        let _ = writeln!(
            out,
            "/// Declared but not defined by the scanned interfaces: only ever behind a pointer.\n#[repr(C)]\npub struct {name} {{\n    _opaque: [u8; 0],\n}}"
        );
    }
    let mut seen = BTreeSet::new();
    for uid in uids {
        if !seen.insert(uid.name.clone()) {
            continue;
        }
        let bytes = uid
            .data4
            .iter()
            .map(|byte| format!("{byte:#04x}"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            out,
            "pub const {}: {} = _acfUID {{ Data1: {:#010x}, Data2: {:#06x}, Data3: {:#06x}, Data4: [{bytes}] }};",
            uid.name, uid.ty, uid.data1, uid.data2, uid.data3
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::scan_header;

    const STRINGLIKE: &str = r#"
        class IBox
        {
        public:
            virtual ~IBox () {}
            virtual uint32_t Size () const = 0;
            virtual void Fill ( const char * text ) = 0;
            virtual IBox & operator=(const IBox & other) = 0;
            virtual IBox & operator=(const char * text) = 0;
        };
    "#;

    fn fields(source: &str, abi: CxxAbi) -> Vec<String> {
        let header = scan_header("fixture.h", source).unwrap();
        let rust = interfaces(&header.classes, &BTreeSet::new(), &header.uids, abi).unwrap();
        rust.lines()
            .filter_map(|line| line.trim().strip_prefix("pub "))
            .filter_map(|rest| rest.split(':').next())
            .filter(|field| !field.starts_with("struct") && !field.starts_with("const"))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn itanium_gives_the_destructor_two_slots_and_keeps_declaration_order() {
        assert_eq!(
            fields(STRINGLIKE, CxxAbi::Itanium),
            [
                "destructor_complete",
                "destructor_deleting",
                "Size",
                "Fill",
                "operator_assign_0",
                "operator_assign_1",
                "vtbl"
            ]
        );
    }

    #[test]
    fn msvc_gives_the_destructor_one_slot_and_reverses_overloads() {
        assert_eq!(
            fields(STRINGLIKE, CxxAbi::Msvc),
            [
                "destructor_scalar_deleting",
                "Size",
                "Fill",
                "operator_assign_1",
                "operator_assign_0",
                "vtbl"
            ]
        );
    }

    #[test]
    fn msvc_reverses_overloads_in_a_class_without_a_destructor() {
        let source = r#"
            class IPort
            {
            public:
                virtual void Open () = 0;
                virtual void Post ( int32_t value ) = 0;
                virtual void Post ( const char * text ) = 0;
                virtual void Close () = 0;
            };
        "#;
        assert_eq!(
            fields(source, CxxAbi::Msvc),
            ["Open", "Post_1", "Post_0", "Close", "vtbl"]
        );
        assert_eq!(
            fields(source, CxxAbi::Itanium),
            ["Open", "Post_0", "Post_1", "Close", "vtbl"]
        );
    }

    #[test]
    fn derived_interfaces_flatten_their_bases_first() {
        let source = r#"
            class IRoot { public: virtual int32_t Query (const myIID & iid, void ** out) = 0; };
            class IChild : public IRoot { public: virtual void Run () = 0; };
            class IGrandChild : public IChild { public: virtual float Level () const = 0; };
        "#;
        let header = scan_header("fixture.h", source).unwrap();
        let rust = interfaces(
            &header.classes,
            &BTreeSet::new(),
            &header.uids,
            CxxAbi::Msvc,
        )
        .unwrap();
        let grand = rust.split("pub struct IGrandChildVtbl").nth(1).unwrap();
        let query = grand.find("Query").unwrap();
        let run = grand.find("Run").unwrap();
        let level = grand.find("Level").unwrap();
        assert!(query < run && run < level);
        assert!(rust.contains("iid: *const myIID"));
        assert!(rust.contains("out: *mut *mut ::core::ffi::c_void"));
        assert!(rust.contains("pub const SLOTS: usize = 3;"));
    }

    #[test]
    fn a_missing_base_is_an_error() {
        let header = scan_header(
            "fixture.h",
            "class IOrphan : public IMissing { virtual void Run() = 0; };",
        )
        .unwrap();
        let error =
            interfaces(&header.classes, &BTreeSet::new(), &[], CxxAbi::Itanium).unwrap_err();
        assert!(error.to_string().contains("IMissing"));
    }
}
