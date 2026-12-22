//! Remote control pages: labels, ranges, stable IDs and what a controller can't move.

use super::*;

fn with_pages(pages: &str) -> std::result::Result<NovaManifest, String> {
    let text = format!(
        "{MINIMAL}\n[[param]]\nkey = \"meter\"\nrange = [0.0, 1.0]\nreadonly = true\n[[param]]\nkey = \"secret\"\nrange = [0.0, 1.0]\nhidden = true\n{pages}"
    );
    NovaManifest::parse(&text).map_err(|error| error.to_string())
}

#[test]
fn remote_pages_resolve_labels_ranges_and_stable_ids() {
    let manifest = with_pages(
        "[[remote_page]]\nname = \"Main\"\nparams = [\"cutoff\", \"\", { param = \"mode\", label = \"Character\" }]\n\
         [[remote_page]]\nkey = \"sweep\"\nname = \"Sweep\"\nparams = [{ param = \"cutoff\", range = [8000.0, 200.0] }]\n",
    )
    .unwrap();
    let params = manifest.resolved_params().unwrap();
    let pages = manifest.resolved_pages(&params).unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(
        (pages[0].key.as_str(), pages[0].id),
        ("Main", param_id("Main"))
    );
    assert_eq!(pages[1].id, param_id("sweep"));
    assert!(pages.iter().all(|page| page.controls.len() == PAGE_SIZE));
    let main = &pages[0].controls;
    let cutoff = main[0].as_ref().unwrap();
    assert_eq!(
        (cutoff.label.as_str(), cutoff.range),
        ("Cutoff", (20.0, 20000.0))
    );
    assert!(main[1].is_none());
    assert_eq!(main[2].as_ref().unwrap().label, "Character");
    assert_eq!(
        pages[1].controls[0].as_ref().unwrap().range,
        (8000.0, 200.0)
    );
    // The taper's position: 2 kHz on 20 Hz..20 kHz (log) is two thirds of the way.
    assert!((params[0].host_normalized(2000.0) - 2.0 / 3.0).abs() < 1e-12);
}

#[test]
fn remote_pages_reject_what_a_controller_cannot_move() {
    let page = |params: &str| {
        with_pages(&format!(
            "[[remote_page]]\nname = \"P\"\nparams = {params}\n"
        ))
    };
    for (params, expected) in [
        (
            "[\"a\", \"b\", \"c\", \"d\", \"e\", \"f\", \"g\", \"h\", \"i\"]",
            "at most 8",
        ),
        ("[\"nope\"]", "unknown parameter"),
        ("[\"meter\"]", "read-only"),
        ("[{ parm = \"cutoff\" }]", "a table { param, label, range }"),
        ("[\"secret\"]", "hidden"),
        ("[\"cutoff\", \"cutoff\"]", "twice"),
        ("[\"\", \"\"]", "no controls"),
        ("[{ param = \"cutoff\", label = \"\" }]", "label"),
    ] {
        let error = page(params).unwrap_err();
        assert!(error.contains(expected), "{params}: {error}");
    }
    let twice = with_pages(
        "[[remote_page]]\nname = \"P\"\nparams = [\"cutoff\"]\n[[remote_page]]\nname = \"P\"\nparams = [\"mode\"]\n",
    )
    .unwrap_err();
    assert!(twice.contains("key"), "{twice}");
    // Ranges are checked against the resolved range.
    let manifest = page("[{ param = \"cutoff\", range = [10.0, 100.0] }]").unwrap();
    let params = manifest.resolved_params().unwrap();
    let error = manifest.resolved_pages(&params).unwrap_err().to_string();
    assert!(error.contains("inside 20..=20000"), "{error}");
}
