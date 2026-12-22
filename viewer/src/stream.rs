//! A one-slot request mailbox: a pan replaces pending work, never consumes
//! the newer request while cancelling the older one. Only the UI touches GL.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::gl3d::Gl3DState;
use beichen_seedmap::vanilla_engine::{VanillaWorldHandle, VoxelScene};
use beichen_seedmap::voxel3d::{ChunkMesh3D, Voxel3DConfig};
use beichen_seedmap::WorldgenConfig;

const MAX_READY: usize = 16;
// The desktop radius is at most 18. A generation window can grow by at
// most this much in each direction before we rotate the entire cache.
const WINDOW_MARGIN: i32 = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    seed: i64,
    config: WorldgenConfig,
    x: i32,
    z: i32,
    radius: i32,
    voxel: Voxel3DConfig,
}

struct Request {
    epoch: u64,
    world: Arc<VanillaWorldHandle>,
    origin: (i32, i32),
    config: Voxel3DConfig,
    positions: Vec<(i32, i32)>,
}

#[derive(Default)]
struct State {
    next: Option<Request>,
    ready: VecDeque<ChunkMesh3D>,
    error: Option<String>,
    closed: bool,
}

#[derive(Default)]
struct Mailbox {
    epoch: AtomicU64,
    state: Mutex<State>,
    wake: Condvar,
}

impl Mailbox {
    fn serve(&self) {
        let mut scene = None;
        let mut identity = None;
        loop {
            let request = {
                let mut state = self
                    .wake
                    .wait_while(self.state.lock().unwrap(), |s| {
                        s.next.is_none() && !s.closed
                    })
                    .unwrap();
                if state.closed {
                    return;
                }
                state.next.take().expect("woken for work")
            };
            let stale = || self.epoch.load(Ordering::Acquire) != request.epoch;
            let key = (request.world.seed, request.world.config, request.origin);
            let result = (|| {
                if identity != Some(key) {
                    scene = None; // release the previous window before allocating a new one
                    let threads = std::thread::available_parallelism()
                        .map_or(1, |n| n.get().saturating_sub(2).max(1));
                    scene = Some(VoxelScene::new(&request.world, threads)?);
                    identity = Some(key);
                }
                scene.as_mut().expect("initialized scene").render(
                    &request.positions,
                    request.config,
                    stale,
                    |mesh| {
                        let mut state = self
                            .wake
                            .wait_while(self.state.lock().unwrap(), |s| {
                                s.ready.len() >= MAX_READY && !stale()
                            })
                            .unwrap();
                        if !stale() {
                            state.ready.push_back(mesh);
                        }
                    },
                )
            })();
            if let Err(error) = result {
                let mut state = self.state.lock().unwrap();
                if !stale() {
                    state.error = Some(error);
                }
                identity = None;
                scene = None;
            }
        }
    }
}

pub struct ChunkStreamer3D {
    mailbox: Arc<Mailbox>,
    view: Option<View>,
    anchor: Option<(i64, WorldgenConfig, i32, i32)>,
}

impl ChunkStreamer3D {
    pub fn new() -> Self {
        let mailbox = Arc::new(Mailbox::default());
        let worker = mailbox.clone();
        std::thread::Builder::new()
            .name("biomes-stream".into())
            .spawn(move || worker.serve())
            .expect("start 3D worker");
        Self {
            mailbox,
            view: None,
            anchor: None,
        }
    }

    pub fn invalidate(&mut self) {
        self.view = None;
        let mut state = self.mailbox.state.lock().unwrap();
        self.mailbox.epoch.fetch_add(1, Ordering::Release);
        state.next = None;
        state.ready.clear();
        state.error = None;
        self.mailbox.wake.notify_one();
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.mailbox.state.lock().unwrap().error.take()
    }

    pub fn drain_ready(&mut self, max_count: usize) -> Vec<ChunkMesh3D> {
        let mut state = self.mailbox.state.lock().unwrap();
        let n = state.ready.len().min(max_count);
        if n == 0 {
            return Vec::new();
        }
        let meshes = state.ready.drain(..n).collect();
        self.mailbox.wake.notify_one();
        meshes
    }

    pub fn request_around(
        &mut self,
        handle: &Arc<VanillaWorldHandle>,
        x: i32,
        z: i32,
        radius: i32,
        config: Voxel3DConfig,
        renderer: &mut Gl3DState,
    ) {
        let view = View {
            seed: handle.seed,
            config: handle.config,
            x,
            z,
            radius,
            voxel: config,
        };
        if self.view == Some(view) {
            return;
        }
        let reset = self.anchor.is_none_or(|(seed, cfg, ax, az)| {
            seed != view.seed
                || cfg != view.config
                || (x - ax).abs().max((z - az).abs()) > WINDOW_MARGIN
        });
        if reset {
            self.anchor = Some((view.seed, view.config, x, z));
        }
        let (_, _, ax, az) = self.anchor.unwrap();
        let clear = reset || self.view.is_none_or(|old| old.voxel != config);
        self.view = Some(view);
        if clear {
            renderer.queue_clear();
        }
        let mut resident = renderer.loaded_keys();
        let mut positions = VoxelScene::disk(x, z, radius);
        let mut state = self.mailbox.state.lock().unwrap();
        let epoch = self.mailbox.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        state.ready.retain(|mesh| {
            let dx = mesh.cx - x;
            let dz = mesh.cz - z;
            !clear
                && dx * dx + dz * dz <= radius * radius + radius
                && resident.insert((mesh.cx, mesh.cz))
        });
        positions.retain(|p| !resident.contains(p));
        state.error = None;
        state.next = (!positions.is_empty()).then(|| Request {
            epoch,
            world: handle.clone(),
            origin: (ax, az),
            config,
            positions,
        });
        self.mailbox.wake.notify_one();
    }
}

impl Drop for ChunkStreamer3D {
    fn drop(&mut self) {
        let mut state = self.mailbox.state.lock().unwrap();
        self.mailbox.epoch.fetch_add(1, Ordering::Release);
        state.closed = true;
        state.next = None;
        self.mailbox.wake.notify_one();
    }
}
