//! `kAudioUnitProperty_RenderContextObserver` (macOS 11): the block a host calls on its render
//! thread when the render context changes, with the audio workgroup it renders in. Handed to
//! the plugin core, whose own render threads join it.

use std::ffi::c_void;
use std::sync::Arc;

use block2::RcBlock;
use nova_plugin_api::{AudioWorkgroup, PluginAudioWorkgroupExtension};

use crate::sys::RenderContext;

/// The observer block for one instance: every host gets the same one.
pub struct Observer(RcBlock<dyn Fn(*const c_void)>);

impl std::fmt::Debug for Observer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Observer").field(&self.as_ptr()).finish()
    }
}

// SAFETY: the block captures only an `Arc` of a `Send + Sync` extension, and AU hosts call it
// from their render thread, which the extension is made for.
unsafe impl Send for Observer {}
// SAFETY: as above.
unsafe impl Sync for Observer {}

impl Observer {
    /// The block that hands each workgroup the host reports (or none, for a null context) to
    /// `extension`'s `workgroup_changed`, on the host's render thread.
    pub fn new(extension: Arc<dyn PluginAudioWorkgroupExtension>) -> Self {
        Self(RcBlock::new(move |context: *const c_void| {
            crate::guard("au render context observer", (), || {
                // SAFETY: the host's context for the call, or null.
                let context = unsafe { context.cast::<RenderContext>().as_ref() };
                let workgroup = context.and_then(|context| {
                    // SAFETY: the context's workgroup is null or a live `os_workgroup_t`.
                    unsafe { AudioWorkgroup::retain_raw(context.workgroup) }
                });
                extension.workgroup_changed(workgroup);
            });
        }))
    }

    /// The block as an Objective-C getter returns it (AUv3's `renderContextObserver`):
    /// unretained, the instance's own.
    pub fn as_ptr(&self) -> *const c_void {
        (&*self.0 as *const block2::Block<dyn Fn(*const c_void)>).cast()
    }

    /// The block with a +1 reference for the caller, as `AudioUnitGetProperty` hands out
    /// every object. A host that releases it leaves the instance's own reference alone.
    pub fn retained_ptr(&self) -> *const c_void {
        RcBlock::into_raw(self.0.clone()).cast_const().cast()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[derive(Default)]
    struct Changes(AtomicU32);

    impl PluginAudioWorkgroupExtension for Changes {
        fn workgroup_changed(&self, workgroup: Option<AudioWorkgroup>) {
            assert!(workgroup.is_none());
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_host_owns_the_reference_get_property_hands_it() {
        let changes = Arc::new(Changes::default());
        let observer = Observer::new(changes.clone());
        assert_eq!(Arc::strong_count(&changes), 2);
        let handed = observer
            .retained_ptr()
            .cast_mut()
            .cast::<block2::Block<dyn Fn(*const c_void)>>();
        assert_eq!(
            handed.cast_const().cast(),
            observer.as_ptr(),
            "the same block"
        );
        // The instance goes first: the host's reference keeps the block callable.
        drop(observer);
        assert_eq!(Arc::strong_count(&changes), 2);
        // SAFETY: the block is alive through the reference just handed out, which is
        // taken over here and released as a host releases it.
        unsafe {
            (*handed).call((std::ptr::null(),));
            drop(RcBlock::from_raw(handed));
        }
        assert_eq!(changes.0.load(Ordering::Relaxed), 1);
        assert_eq!(
            Arc::strong_count(&changes),
            1,
            "the last reference freed it"
        );
    }
}
