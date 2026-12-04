use std::time::{Instant, SystemTime};

#[derive(Clone, Copy)]
pub struct TimeSample {
    pub monotonic: Instant,
    pub utc: SystemTime,
}

pub trait Clock {
    fn now(&self) -> TimeSample;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> TimeSample {
        TimeSample {
            monotonic: Instant::now(),
            utc: SystemTime::now(),
        }
    }
}
