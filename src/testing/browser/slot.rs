use std::fs::{File, OpenOptions, TryLockError};
use std::time::Duration;

use super::executable::Executable;

#[derive(Debug)]
pub(super) struct Slot {
    lock: File,
    pub(super) number: usize,
    pub(super) executable: &'static Executable,
}

impl Slot {
    pub(super) async fn lease() -> Self {
        let executable = Executable::find();
        let (lock, number) = lock_slot().await;

        Self {
            lock,
            number,
            executable,
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // Closing the file isn't enough, since a spawned process may hold a copy of its descriptor...
        let _ = self.lock.unlock();
    }
}

async fn lock_slot() -> (File, usize) {
    let max = std::env::var("BROWSER_MAX_SESSIONS")
        .ok()
        .and_then(|max| max.trim().parse::<usize>().ok())
        .filter(|&max| max > 0)
        .unwrap_or_else(|| {
            // More than 8 browsers could fill the memory of a machine with many cores...
            std::thread::available_parallelism().map_or(1, |cores| cores.get().min(8))
        });
    let directory = super::directory();

    loop {
        for number in 1..=max {
            let path = directory.join(format!("{number}.lock"));
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .unwrap_or_else(|error| panic!("the browser slot `{}` couldn't be opened: {error}", path.display()));
            match file.try_lock() {
                Ok(()) => return (file, number),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => {
                    panic!("the browser slot `{}` couldn't be locked: {error}", path.display())
                }
            }
        }

        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
