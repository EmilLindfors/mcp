//! A simulated camera, for host tests and the stdio demo. It shows a drawing, or any
//! JPEG file.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::vec::Vec;

use crate::{Camera, Problem, Shot, Size};

/// A drawing of a desk with a lamp and a red mug.
pub const DESK: &[u8] = include_bytes!("desk.jpg");

/// What the camera sees.
#[derive(Debug)]
pub struct World {
    /// Time, which whoever polls the camera has to set.
    pub now_ms: u64,
    /// How long a picture takes.
    pub takes_ms: u64,
    /// The JPEG file that the camera makes, whatever size it's asked for. Without one,
    /// it doesn't answer.
    pub scene: Option<Vec<u8>>,
    /// If set, `scene` comes from this file each time a picture is taken. If there is
    /// no such file, the camera doesn't answer.
    pub file: Option<PathBuf>,
    /// The sizes of the pictures so far.
    pub taken: Vec<Size>,
}

impl World {
    fn look(&mut self) {
        if let Some(file) = &self.file {
            self.scene = std::fs::read(file).ok();
        }
    }
}

/// Handle to a shared world.
pub type Room = Rc<RefCell<World>>;

/// The simulated camera.
pub struct SimCamera {
    room: Room,
    ready_ms: u64,
    result: Result<Vec<u8>, Problem>,
}

/// A camera in front of [`DESK`], which takes its pictures at once.
pub fn room() -> (Room, SimCamera) {
    let room = Rc::new(RefCell::new(World {
        now_ms: 0,
        takes_ms: 0,
        scene: Some(DESK.to_vec()),
        file: None,
        taken: Vec::new(),
    }));
    let camera = SimCamera {
        room: room.clone(),
        ready_ms: 0,
        result: Ok(Vec::new()),
    };
    (room, camera)
}

impl Camera for SimCamera {
    fn answers(&mut self) -> Option<bool> {
        let mut world = self.room.borrow_mut();
        world.look();
        Some(world.scene.is_some())
    }

    fn take(&mut self, size: Size) {
        assert_ne!(self.check(), Shot::Busy, "it can only take one at a time");
        let mut world = self.room.borrow_mut();
        world.look();
        world.taken.push(size);
        self.ready_ms = world.now_ms + world.takes_ms;
        self.result = world.scene.clone().ok_or(Problem::NoAnswer);
    }

    fn check(&mut self) -> Shot {
        match &self.result {
            _ if self.room.borrow().now_ms < self.ready_ms => Shot::Busy,
            Ok(_) => Shot::Ready,
            Err(problem) => Shot::Failed(*problem),
        }
    }

    fn jpeg(&self) -> &[u8] {
        self.result.as_deref().unwrap_or_default()
    }
}
