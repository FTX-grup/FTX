//! Runs in its own test binary so the sampled process has no unrelated tests.
#![cfg(windows)]

use ftx::{
    modpacks::{Pack, add_local_mods, create, verify_mods_strict},
    progress::Progress,
};
use std::{
    fs,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

fn handles() -> u32 {
    let mut count = 0;
    // SAFETY: the pseudohandle is always valid in this process and count is writable.
    assert_ne!(
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) },
        0
    );
    count
}

#[test]
fn bulk_add_keeps_open_files_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("packs");
    let sources = dir.path().join("sources");
    fs::create_dir(&sources).unwrap();
    let task = Progress::new();
    let info = Pack {
        name: "Bulk files".into(),
        game: "1.21.4".into(),
        loader: "fabric".into(),
        version: "0.16.10".into(),
    };
    let entry = create(&root, &info, None, &[], None, false, &task).unwrap();
    let files: Vec<_> = (0..384u32)
        .map(|i| {
            let source = sources.join(format!("fixture-{i}.jar"));
            fs::write(&source, i.to_le_bytes()).unwrap(); // inert, never executed
            source
        })
        .collect();
    let done = AtomicBool::new(false);
    let baseline = handles();
    let peak = thread::scope(|scope| {
        let observer = scope.spawn(|| {
            let mut high = handles();
            while !done.load(Ordering::Acquire) {
                high = high.max(handles());
                thread::sleep(Duration::from_millis(1));
            }
            high
        });
        let result = add_local_mods(&root, &entry, &files, &task);
        done.store(true, Ordering::Release);
        let peak = observer.join().unwrap();
        result.unwrap();
        peak
    });
    eprintln!("bulk local import, 384 files: baseline={baseline}, peak={peak}");
    assert!(
        peak <= baseline + 32,
        "handles grew with batch size: {baseline} -> {peak}"
    );
    verify_mods_strict(&root, &entry, &task).unwrap();
    assert_eq!(
        fs::read_dir(entry.game_dir().join("mods")).unwrap().count(),
        files.len()
    );
}
