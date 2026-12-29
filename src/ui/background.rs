//! Bounded background work used by the GUI. Never performs file I/O or waits
//! for worker completion on the event-loop thread.
use super::*;
use std::{
    io::Read,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Debug)]
pub(super) struct BackgroundFailed;

impl std::fmt::Display for BackgroundFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Background operation failed")
    }
}
impl std::error::Error for BackgroundFailed {}

pub(super) fn worker_failed() -> anyhow::Error {
    // Do not expose a panic payload: it may include paths or credentials.
    BackgroundFailed.into()
}

pub(super) fn spawn_event(
    tx: &mpsc::Sender<Event>,
    ctx: &egui::Context,
    failure: impl Fn() -> Event + Send + Sync + 'static,
    work: impl FnOnce() -> Event + Send + 'static,
) {
    let fallback = Arc::new(failure);
    let thread_fallback = fallback.clone();
    let sender = tx.clone();
    let repaint = ctx.clone();
    let spawned = thread::Builder::new().spawn(move || {
        let event = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| thread_fallback());
        let _ = sender.send(event);
        repaint.request_repaint();
    });
    if spawned.is_err() {
        let _ = tx.send(fallback());
        ctx.request_repaint();
    }
}

type TaskFn = Box<dyn FnOnce() + Send>;

struct Task {
    run: TaskFn,
    fail: TaskFn,
}

#[derive(Default)]
struct QueueState {
    active: bool,
    pending: Option<Task>,
}

/// The catalogue and loader metadata only need the newest generation. One
/// active request and one replacement are kept; cancelled generations are not
/// allowed to accumulate one blocked thread per UI refresh.
#[derive(Clone, Default)]
pub(super) struct LatestQueue {
    state: Arc<Mutex<QueueState>>,
}
impl LatestQueue {
    pub(super) fn submit(
        &self,
        work: impl FnOnce() + Send + 'static,
        failure: impl FnOnce() + Send + 'static,
    ) {
        let launch = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.pending = Some(Task {
                run: Box::new(work),
                fail: Box::new(failure),
            });
            if state.active {
                false
            } else {
                state.active = true;
                true
            }
        };
        if !launch {
            return;
        }
        let queue = self.state.clone();
        if thread::Builder::new()
            .spawn(move || {
                loop {
                    let task = {
                        let mut state = queue.lock().unwrap_or_else(|e| e.into_inner());
                        match state.pending.take() {
                            Some(task) => Some(task),
                            None => {
                                state.active = false;
                                None
                            }
                        }
                    };
                    let Some(Task { run, fail }) = task else {
                        return;
                    };
                    if catch_unwind(AssertUnwindSafe(run)).is_err() {
                        fail();
                    }
                }
            })
            .is_err()
        {
            let task = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.active = false;
                state.pending.take()
            };
            if let Some(task) = task {
                (task.fail)();
            }
        }
    }
}

const MAX_THUMBNAILS: usize = 64;
const ICON_QUEUE: usize = 16;
const ICON_BYTES: u64 = 2 * 1024 * 1024;

struct IconRequest {
    epoch: u64,
    folder: PathBuf,
}
struct IconResult {
    epoch: u64,
    folder: PathBuf,
    image: Option<egui::ColorImage>,
}
struct IconLane {
    tx: mpsc::SyncSender<IconRequest>,
    rx: mpsc::Receiver<IconResult>,
}
enum IconState {
    Loading,
    Ready(Option<egui::TextureHandle>),
}
struct IconEntry {
    state: IconState,
    touched: u64,
}

/// One decoder thread, a bounded request queue and a fixed-size texture cache.
/// Missing/invalid images are cached too, so repainting never rereads a file.
#[derive(Default)]
pub(super) struct ThumbnailCache {
    epoch: Arc<AtomicU64>,
    entries: HashMap<PathBuf, IconEntry>,
    lane: Option<IconLane>,
    unavailable: bool,
    clock: u64,
}
impl ThumbnailCache {
    pub(super) fn reset(&mut self) {
        self.epoch.fetch_add(1, Ordering::Relaxed);
        self.entries.clear();
        self.unavailable = false;
    }

    fn start(&mut self, ctx: &egui::Context) {
        if self.lane.is_some() || self.unavailable {
            return;
        }
        let (tx, requests) = mpsc::sync_channel::<IconRequest>(ICON_QUEUE);
        let (results, rx) = mpsc::channel();
        let epoch = self.epoch.clone();
        let repaint = ctx.clone();
        let spawned = thread::Builder::new().spawn(move || {
            while let Ok(request) = requests.recv() {
                if request.epoch != epoch.load(Ordering::Relaxed) {
                    repaint.request_repaint();
                    continue;
                }
                let image = catch_unwind(AssertUnwindSafe(|| decode_thumbnail(&request.folder)))
                    .unwrap_or(None);
                if results
                    .send(IconResult {
                        epoch: request.epoch,
                        folder: request.folder,
                        image,
                    })
                    .is_err()
                {
                    break;
                }
                repaint.request_repaint();
            }
        });
        if spawned.is_ok() {
            self.lane = Some(IconLane { tx, rx });
        } else {
            self.unavailable = true;
        }
    }

    fn drain(&mut self, ctx: &egui::Context) {
        let Some(lane) = self.lane.as_ref() else {
            return;
        };
        for result in lane.rx.try_iter() {
            if result.epoch != self.epoch.load(Ordering::Relaxed) {
                continue;
            }
            if let Some(entry) = self.entries.get_mut(&result.folder) {
                entry.state = IconState::Ready(result.image.map(|image| {
                    ctx.load_texture("instance-icon", image, egui::TextureOptions::LINEAR)
                }));
            }
        }
    }

    pub(super) fn texture(
        &mut self,
        ctx: &egui::Context,
        folder: &Path,
    ) -> Option<egui::TextureId> {
        self.drain(ctx);
        self.clock = self.clock.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(folder) {
            entry.touched = self.clock;
            return match &entry.state {
                IconState::Ready(Some(texture)) => Some(texture.id()),
                _ => None,
            };
        }
        self.start(ctx);
        let lane = self.lane.as_ref()?;
        if self.entries.len() >= MAX_THUMBNAILS {
            // Do not evict in-flight requests and enqueue duplicates.
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| matches!(&entry.state, IconState::Ready(_)))
                .min_by_key(|(_, entry)| entry.touched)
                .map(|(folder, _)| folder.clone())?;
            self.entries.remove(&oldest);
        }
        if lane
            .tx
            .try_send(IconRequest {
                epoch: self.epoch.load(Ordering::Relaxed),
                folder: folder.to_path_buf(),
            })
            .is_ok()
        {
            self.entries.insert(
                folder.to_path_buf(),
                IconEntry {
                    state: IconState::Loading,
                    touched: self.clock,
                },
            );
        }
        // If the queue is full, the next result requests a repaint; retry only
        // if the row remains visible. Render the existing fallback meantime.
        None
    }
}

fn decode_thumbnail(folder: &Path) -> Option<egui::ColorImage> {
    let path = folder.join("icon.png");
    // Catalog folders may be changed while the GUI is open. Reject linked
    // ancestors and never allocate based only on a stale file length.
    for ancestor in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        backend::no_link(ancestor).ok()?;
    }
    let file = std::fs::File::open(&path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > ICON_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(ICON_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > ICON_BYTES {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    limits.max_alloc = Some(8 * 1024 * 1024);
    reader.limits(limits);
    let rgba = reader
        .decode()
        .ok()?
        .resize(128, 128, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panic_returns_a_terminal_event_without_payload() {
        let (tx, rx) = mpsc::channel();
        let ctx = egui::Context::default();
        spawn_event(
            &tx,
            &ctx,
            || Event::JobDone(None, Err(worker_failed())),
            || panic!("synthetic secret not included in event"),
        );
        let Event::JobDone(None, Err(error)) = rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("worker must send terminal failure");
        };
        assert_eq!(error.to_string(), "Background operation failed");
    }

    #[test]
    fn latest_queue_coalesces_waiting_generations_and_recovers_from_panic() {
        let queue = LatestQueue::default();
        let (started, ready) = mpsc::channel();
        let (release, stop) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let first = tx.clone();
        let failed = tx.clone();
        queue.submit(
            move || {
                started.send(()).unwrap();
                stop.recv().unwrap();
                first.send(1).unwrap();
                panic!("synthetic worker panic");
            },
            move || {
                failed.send(10).unwrap();
            },
        );
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let skipped = tx.clone();
        queue.submit(
            move || {
                skipped.send(2).unwrap();
            },
            || {},
        );
        queue.submit(
            move || {
                tx.send(3).unwrap();
            },
            || {},
        );
        release.send(()).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 10);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 3);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn thumbnail_first_frame_never_decodes_and_cache_stays_bounded() {
        let temp = tempfile::tempdir().unwrap();
        image::RgbaImage::from_pixel(16, 16, image::Rgba([50, 100, 150, 255]))
            .save(temp.path().join("icon.png"))
            .unwrap();
        let ctx = egui::Context::default();
        let mut cache = ThumbnailCache::default();
        assert!(cache.texture(&ctx, temp.path()).is_none());
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while cache.texture(&ctx, temp.path()).is_none() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        for index in 0..200 {
            cache.texture(&ctx, &temp.path().join(format!("missing-{index}")));
            assert!(cache.entries.len() <= MAX_THUMBNAILS);
        }
        cache.reset();
        assert!(cache.entries.is_empty());
        assert!(cache.texture(&ctx, temp.path()).is_none());
    }
}
