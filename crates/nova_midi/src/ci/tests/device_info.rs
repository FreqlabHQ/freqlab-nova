//! The `DeviceInfo` resource's name fields.

use super::*;

#[test]
fn device_info_carries_the_device_names_as_7_bit_json() {
    let me = Muid::new(0x1111);
    let mut responder = Responder::new(me, DeviceInfo::default(), &[])
        .with_properties(&["Patch"])
        .with_device_names(DeviceNames {
            manufacturer: "Søren \"Synths\"",
            family: "Back\\slash",
            model: "Tab\there 𝄞",
            version: "1.2.3",
        });
    let mut request = Vec::new();
    encode(
        Header {
            address: Address::FunctionBlock,
            version: VERSION,
            source: Muid::new(0x2222),
            destination: me,
        },
        &Message::PropertyGet(Property {
            request_id: 3,
            header: br#"{"resource":"DeviceInfo"}"#,
            ..Property::default()
        }),
        &mut request,
    )
    .unwrap();
    let mut out = Vec::new();
    assert_eq!(responder.handle(&request, &mut out), None);
    let replies = messages(&out);
    let Message::PropertyGetReply(reply) = replies[0].1 else {
        panic!("{:?}", replies[0].1)
    };
    assert_eq!(replies.len(), 1);
    assert_eq!(
        std::str::from_utf8(reply.data).unwrap(),
        [
            r#"{"manufacturerId":[0,0,0],"familyId":[0,0],"modelId":[0,0],"versionId":[0,0,0,0],"#,
            r#""manufacturer":"S\u00f8ren \"Synths\"","family":"Back\\slash","#,
            r#""model":"Tab\u0009here \ud834\udd1e","version":"1.2.3"}"#,
        ]
        .concat()
    );
    assert!(reply.data.iter().all(|byte| *byte < 0x80));
}
