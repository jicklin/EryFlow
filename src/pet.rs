use crate::network::Network;
use std::time::Instant;

unsafe extern "C" {
    fn ery_pet_update(slot: i32, count: i32, elapsed: u64, mode: i32, dog: i32) -> i32;
    fn ery_pet_stop();
}

pub struct Pet {
    dog: bool,
    walk: bool,
    delivery: bool,
    running: bool,
    failed: bool,
    local_epoch: Instant,
}

impl Pet {
    pub fn new(walk: bool, delivery: bool, dog: bool) -> Self {
        Self {
            dog,
            walk,
            delivery,
            running: false,
            failed: false,
            local_epoch: Instant::now(),
        }
    }

    pub fn configure(&mut self, walk: bool, delivery: bool, dog: bool) {
        self.dog = dog;
        self.walk = walk;
        self.delivery = delivery;
        self.failed = false;
    }

    fn hide(&mut self) {
        if self.running {
            unsafe { ery_pet_stop() };
            self.running = false;
        }
    }

    pub fn update(&mut self, network: Option<&Network>) -> bool {
        if self.failed {
            return true;
        }
        let mode = network.filter(|_| self.delivery).map_or(0, |net| {
            let file = net.files.view();
            match (
                file.active,
                file.received,
                file.pending,
                file.started.is_some(),
            ) {
                (true, true, true, _) => 2,
                (true, false, _, false) => 1,
                (true, false, _, true) => 3,
                _ => 0,
            }
        });
        if !self.walk && mode == 0 {
            self.hide();
            return true;
        }
        let (slot, count, elapsed) = if self.walk {
            network.and_then(Network::pet_route).unwrap_or((
                0,
                1,
                self.local_epoch.elapsed().as_millis() as u64,
            ))
        } else {
            (0, 0, 0)
        };
        self.failed = unsafe {
            ery_pet_update(
                i32::from(slot),
                i32::from(count),
                elapsed,
                mode,
                i32::from(self.dog),
            )
        } == 0;
        self.running = !self.failed;
        !self.failed
    }
}

impl Drop for Pet {
    fn drop(&mut self) {
        unsafe { ery_pet_stop() };
    }
}
