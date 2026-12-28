//! A panic of the supervisor's thread ends its epoch though standard error is blocked (spec 6 slice
//! S6a part 3b-4b). It is its own test binary: a panic hook is the whole process's, so beside
//! other tests it would change what their panics print.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use common::{Pki, lender};
use fbx_custody_service::pass::{End, Report};
use fbx_custody_service::supervisor::{RENEW_EVERY, State, Supervisor, Why, quiet_panics};
use fbx_custody_service::{Clock, Holder, Lease, TestClock};

const RAIL: &str = "BTC/bitcoin-regtest";

/// A clock that, once dead, panics at each reading by the supervisor's thread. It counts the waits.
#[derive(Debug, Clone, Default)]
struct Panics {
    time: TestClock,
    dead: Arc<AtomicBool>,
    waits: Arc<AtomicUsize>,
}

fn on_its_thread() -> bool {
    std::thread::current().name() == Some("custody-lease")
}

impl Clock for Panics {
    fn now(&self) -> Duration {
        let dead = on_its_thread() && self.dead.load(Ordering::SeqCst);
        assert!(!dead, "the clock is dead");
        self.time.now()
    }

    fn until(&self, at: Duration) -> impl Future<Output = ()> + Send + use<> {
        self.waits.fetch_add(1, Ordering::SeqCst);
        self.time.until(at)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panic_with_a_blocked_error_output_still_ends_the_epoch() {
    let (prints, printed) = std::sync::mpsc::channel();
    let (_unblock, blocked) = std::sync::mpsc::channel::<()>();
    let blocked = std::sync::Mutex::new(blocked);
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let name = std::thread::current().name().map(str::to_owned);
        let _ended = prints.send(name);
        if on_its_thread() {
            let _ended = blocked.lock().map(|blocked| blocked.recv());
        }
        print(panic);
    }));
    quiet_panics();
    let (pki, clock) = (Pki::new(), Panics::default());
    let (lease, time) = (Lease::new(Holder(1), clock.clone()), clock.time.clone());
    let (exchange, _asked) = lender(&pki, move || time.now()).await;
    let supervisor = Supervisor::start(&pki.client_of(exchange.port), &lease, &[RAIL.to_owned()]);
    let supervisor = supervisor.expect("a supervisor");
    let mut reader = supervisor.reader();
    supervisor.progress().passes(&[Report {
        rail: RAIL.to_owned(),
        started: Duration::ZERO,
        end: End::NotHolding,
        pages: Vec::new(),
        pending: Vec::new(),
        standing: BTreeMap::new(),
        backup: None,
    }]);
    let mut seen = Vec::new();
    for held in [true, false] {
        if !held {
            let at_rest = tokio::time::timeout(Duration::from_secs(10), async {
                while clock.waits.load(Ordering::SeqCst) < 2 {
                    tokio::task::yield_now().await;
                }
            });
            at_rest.await.expect("its renewals and its deadline wait");
            clock.dead.store(true, Ordering::SeqCst);
            clock.time.advance(RENEW_EVERY);
        }
        let told = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match reader.changed().await {
                    State::Held(_) if held => return None,
                    State::Stopped(ended) => return Some(ended.why),
                    _ => {}
                }
            }
        });
        seen.push(told.await);
    }
    assert_eq!(seen, [Ok(None), Ok(Some(Why::Died))], "held, then stopped");
    let deadline = |held: &Option<_>| held.map(|held: fbx_custody_service::Held| held.deadline);
    let read: Vec<_> = lease.history().iter().map(deadline).collect();
    let ended = [None, Some(Duration::from_secs(30)), None];
    assert_eq!(read, ended, "ended at 10 s, before it would lapse");
    let another = std::thread::Builder::new().name("another".to_owned());
    let another = another.spawn(|| panic!("another thread's"));
    let failed = another.expect("a thread").join().is_err();
    let printed: Vec<_> = printed.try_iter().collect();
    let others = (failed, printed);
    assert_eq!(others, (true, vec![Some("another".to_owned())]), "printed");
}
