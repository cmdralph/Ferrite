//! The worker-process pool with real `wpt worker` processes: a hanging
//! test is TIMEOUT, an aborting or exiting worker is CRASH for its current
//! test only, workers are restarted and recycled, and every test gets
//! exactly one result in order.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use ferrite_tests::manifest::{self, DiscoveryOptions};
use ferrite_tests::paths::Locations;
use ferrite_tests::pool::{FAULTS_ENV, PoolOptions, run_pool};
use ferrite_tests::runner::Status;

#[test]
fn hangs_and_crashes_are_isolated() {
    let locations = Locations::from_env().unwrap();
    let mut entries = manifest::discover(
        &locations,
        &["ferrite".to_string()],
        DiscoveryOptions::default(),
    )
    .unwrap();
    assert!(entries.len() >= 10);
    let hang = "ferrite/block/stacking-001.html";
    let abort = "ferrite/colors/notations-001.html";
    let exit = "ferrite/text/ahem-box-001.html";
    let mut skipped = entries[0].clone();
    skipped.id = "ferrite/skipped.html".into();
    skipped.notrun = Some("script".into());
    entries.push(skipped);
    let opts = PoolOptions {
        jobs: 2,
        timeout: Duration::from_secs(5),
        max_images: 0,
        exe: PathBuf::from(env!("CARGO_BIN_EXE_wpt")),
        restart_after: 4,
        verbose: false,
        env: vec![(
            FAULTS_ENV.to_string(),
            format!("hang={hang};abort={abort};exit={exit}"),
        )],
    };
    let mut seen = 0usize;
    let outcome = run_pool(&entries, &locations, &opts, &mut |_| seen += 1).unwrap();
    assert_eq!(seen, entries.len());
    assert_eq!(outcome.results.len(), entries.len());
    for (e, r) in entries.iter().zip(&outcome.results) {
        assert_eq!(e.id, r.id);
        let status = r.status;
        match e.id.as_str() {
            id if id == hang => assert_eq!(status, Status::Timeout, "{r:?}"),
            id if id == abort => {
                assert_eq!(status, Status::Crash, "{r:?}");
                if cfg!(unix) {
                    assert!(
                        r.message.as_deref().unwrap_or("").contains("signal"),
                        "{r:?}"
                    );
                }
            }
            id if id == exit => {
                assert_eq!(status, Status::Crash, "{r:?}");
                assert!(r.message.as_deref().unwrap_or("").contains('7'), "{r:?}");
            }
            "ferrite/skipped.html" => assert_eq!(status, Status::NotRun),
            _ => assert!(
                matches!(status, Status::Pass | Status::Fail),
                "{} unexpectedly {:?}: {:?}",
                e.id,
                status,
                r.message
            ),
        }
    }
    assert!(outcome.worker_restarts >= 3, "{}", outcome.worker_restarts);
    assert!(outcome.engine_paints.is_some());
}
