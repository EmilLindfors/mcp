//! The camera that remembers its last picture in a file.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use camera::Photographer;
use camera::remember::Remembering;
use camera::sim::{DESK, Room, SimCamera, room};
use mcp_device::device::{CallError, CallMeta, Device};
use serde_json::Value;

type Camera = Remembering<Photographer<SimCamera>>;

/// An empty folder for one test.
fn folder(name: &str) -> PathBuf {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir(&folder).unwrap();
    folder
}

fn start(file: &Path) -> (Room, Camera) {
    let (room, camera) = room();
    let camera = Remembering::new(Photographer::new(camera), file.into()).unwrap();
    (room, camera)
}

fn call(room: &Room, camera: &mut Camera, tool: &str) -> Result<Value, CallError> {
    let meta = CallMeta {
        now_ms: room.borrow().now_ms,
        ..CallMeta::default()
    };
    let mut out = String::new();
    camera.call(tool, &mut std::iter::empty(), meta, &mut out)?;
    Ok(serde_json::from_str(&out).expect(&out))
}

/// The desk with a comment in the file, so that it's another picture.
fn other(n: u8) -> Vec<u8> {
    let mut jpeg = DESK.to_vec();
    jpeg.splice(2..2, [0xFF, 0xFE, 0, 3, n]);
    jpeg
}

#[test]
fn the_picture_before() {
    let folder = folder("before");
    let file = folder.join("last.jpg");
    let (room, mut camera) = start(&file);
    let first = call(&room, &mut camera, "look").unwrap();
    assert!(first["previous_age_s"].is_null());
    assert_eq!(camera.previous_jpeg(), None);

    room.borrow_mut().scene = Some(other(1));
    let second = call(&room, &mut camera, "look").unwrap();
    assert_eq!(second["previous_age_s"], 0);
    assert_eq!(second["width"], 640);
    assert!(camera.jpeg() == Some(&other(1)));
    assert!(camera.previous_jpeg() == Some(DESK));

    // Also after a restart, and an hour later.
    let hour_ago = SystemTime::now() - Duration::from_secs(3600);
    let kept = fs::File::options().write(true).open(&file).unwrap();
    kept.set_modified(hour_ago).unwrap();
    let (room, mut camera) = start(&file);
    let third = call(&room, &mut camera, "look").unwrap();
    assert_eq!(third["previous_age_s"], 3600);
    assert!(camera.previous_jpeg() == Some(&other(1)));
    assert!(fs::read(&file).unwrap() == DESK);

    // Other calls have no pictures, and nothing else is left in the folder.
    let state = call(&room, &mut camera, "read_state").unwrap();
    assert!(state["previous_age_s"].is_null());
    assert_eq!(camera.previous_jpeg(), None);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
}

#[test]
fn without_a_picture_the_last_one_stays() {
    let file = folder("fails").join("last.jpg");
    let (room, mut camera) = start(&file);
    call(&room, &mut camera, "look").unwrap();
    call(&room, &mut camera, "look").unwrap();
    room.borrow_mut().scene = None;
    let result = call(&room, &mut camera, "look");
    assert_eq!(result, Err(CallError::Transmit));
    assert_eq!(camera.previous_jpeg(), None);
    // Nor does a call that has to wait change it.
    room.borrow_mut().scene = Some(other(1));
    room.borrow_mut().takes_ms = 500;
    assert!(call(&room, &mut camera, "look").is_err());
    assert!(fs::read(&file).unwrap() == DESK);
    room.borrow_mut().now_ms += 500;
    call(&room, &mut camera, "look").unwrap();
    assert!(camera.previous_jpeg() == Some(DESK));
}

#[cfg(unix)]
#[test]
fn nobody_else_can_read_it() {
    use std::os::unix::fs::PermissionsExt;
    let file = folder("private").join("last.jpg");
    fs::write(file.with_extension("jpg.new"), "left over").unwrap();
    let (room, mut camera) = start(&file);
    call(&room, &mut camera, "look").unwrap();
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// It could be anything, if the name is wrong.
#[test]
fn another_file_is_safe() {
    let folder = folder("other");
    let file = folder.join("letter.txt");
    let (looks, mut camera) = start(&file);
    fs::write(&file, "Dear").unwrap();
    call(&looks, &mut camera, "look").unwrap();
    assert!(camera.jpeg().is_some());
    assert_eq!(fs::read(&file).unwrap(), b"Dear");

    for file in [file, folder.clone(), folder.join("no").join("last.jpg")] {
        let camera = Photographer::new(room().1);
        assert!(Remembering::new(camera, file.clone()).is_err(), "{file:?}");
    }
    assert_eq!(fs::read(folder.join("letter.txt")).unwrap(), b"Dear");
}
