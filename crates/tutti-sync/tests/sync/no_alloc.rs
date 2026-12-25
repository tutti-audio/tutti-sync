use crate::common::{at, clock_period, hz, seconds};
use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use tutti_sync::DelayLockedLoop;

#[global_allocator]
static ALLOCATOR: AllocDisabler = AllocDisabler;

#[test]
fn the_loop_does_not_allocate() {
    let period = clock_period(120.0);
    assert_no_alloc(|| {
        let mut filter = DelayLockedLoop::new(hz(2.0), at(0.0), seconds(period)).unwrap();
        for n in 1..100 {
            filter.tick(at(f64::from(n) * period));
            core::hint::black_box(filter.phase(at(f64::from(n) * period)));
        }
        filter.set_bandwidth(hz(0.5));
        core::hint::black_box(filter.period());
    });
}
