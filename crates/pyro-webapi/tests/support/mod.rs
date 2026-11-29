pub mod network;

/// The embedder's fake-capture-device switch is one flag of the whole process, and the tests of this binary run
/// on threads of one process: a test that needs it on (or off) holds this guard, which serializes them and puts
/// the flag back off when it ends, so no test sees another's setting.
pub struct FakeMediaDevices(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl FakeMediaDevices {
    pub fn set(on: bool) -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        // (A test that panicked while holding it leaves nothing the next one depends on.)
        let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        pyro_webapi::set_fake_media_devices(on);
        Self(guard)
    }
}

impl Drop for FakeMediaDevices {
    fn drop(&mut self) {
        pyro_webapi::set_fake_media_devices(false);
    }
}
