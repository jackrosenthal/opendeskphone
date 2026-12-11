//! Task spawning: the application's tasks are boxed futures, since
//! `embassy_executor::task` functions cannot be generic, and rsipstack's
//! background futures reach the executor through a plain function.

use alloc::boxed::Box;
use core::future::Future;
use core::pin::Pin;

use embassy_executor::raw::TaskStorage;
use embassy_executor::{SendSpawner, Spawner};
use embassy_sync::once_lock::OnceLock;

static SEND: OnceLock<SendSpawner> = OnceLock::new();

/// rsipstack's peak in the simulator is 10, with 8 registered lines and 8
/// calls placed at once.
#[embassy_executor::task(pool_size = 32)]
async fn sip_job(f: Pin<Box<dyn Future<Output = ()> + Send>>) {
    f.await
}

/// The user agent's [`opendeskphone_sip::transport::embassy::SpawnFn`].
pub fn sip_spawn(f: Box<dyn Future<Output = ()> + Send>) {
    let Some(s) = SEND.try_get() else {
        return log::error!("sip: spawn before start");
    };
    match sip_job(Box::into_pin(f)) {
        Ok(t) => s.spawn(t),
        Err(_) => log::error!("sip: the task pool is full"),
    }
}

pub fn init(spawner: Spawner) {
    let _ = SEND.init(spawner.make_send());
}

/// Spawns `f` in task storage taken from the heap and never freed: the
/// application spawns each task once, and most run until reboot, so the
/// tasks take what the board's line count needs.
pub fn spawn(spawner: Spawner, f: impl Future<Output = ()> + 'static) {
    type Task = Pin<Box<dyn Future<Output = ()>>>;
    let storage: &'static TaskStorage<Task> = Box::leak(Box::new(TaskStorage::new()));
    let task = storage.spawn(|| Box::pin(f) as Task);
    spawner.spawn(task.expect("new task storage is free"));
}
