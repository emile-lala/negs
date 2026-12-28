//! Cameras through ImageCaptureCore, which Image Capture and Lightroom use.
//! It is asked for everything on the main thread; a download is waited for
//! on the import's own.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError, Weak, mpsc};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use async_channel::{Receiver, Sender};
use block2::RcBlock;
use negs_app::imports::Signature;
use negs_app::transfer;
use objc::declare::ClassDecl;
use objc::runtime::{BOOL, Class, NO, Object, Sel, YES};
use objc::{class, msg_send, sel, sel_impl};

use super::Connected;

type Id = *mut Object;

/// `ICDeviceTypeMaskCamera | ICDeviceLocationTypeMaskLocal`.
const LOCAL_CAMERAS: usize = 0x1 | 0x100;
/// How often a download looks for a cancel or an unplugged camera.
const CHECK_EVERY: Duration = Duration::from_millis(100);
/// How long one that was cancelled may take to let go of its file.
const LET_GO: Duration = Duration::from_secs(2);

#[link(name = "ImageCaptureCore", kind = "framework")]
unsafe extern "C" {
    static ICImageSourceThumbnailMaxPixelSize: Id;
    static ICDownloadsDirectoryURL: Id;
    static ICSaveAsFilename: Id;
}

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(queue: *const c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

/// An object kept for as long as this is.
struct Kept(Id);

// The objects are only messaged on the main thread; retain and release are
// atomic.
unsafe impl Send for Kept {}
unsafe impl Sync for Kept {}

impl Kept {
    fn new(object: Id) -> Self {
        Self(unsafe { msg_send![object, retain] })
    }

    fn id(&self) -> Id {
        self.0
    }
}

impl Clone for Kept {
    fn clone(&self) -> Self {
        Self::new(self.0)
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        let _: () = unsafe { msg_send![self.0, release] };
    }
}

type Opened = Result<Arc<Catalog>, String>;

struct Device {
    object: Kept,
    name: String,
    opening: Option<Sender<Opened>>,
    /// Its last session is being closed. The next one has to wait for that,
    /// or the camera never says it's ready.
    closing: bool,
    catalog: Weak<Catalog>,
}

#[derive(Default)]
struct State {
    devices: Vec<Device>,
    changed: Option<Sender<()>>,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: Mutex<State> = Mutex::new(State { devices: Vec::new(), changed: None });
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

struct File {
    object: Kept,
    signature: Signature,
    modified: SystemTime,
    day: String,
}

/// The photographs on an open camera, by `camera/folder/name`. Dropped, it
/// closes the session.
pub struct Catalog {
    device: Kept,
    files: BTreeMap<PathBuf, File>,
    gone: AtomicBool,
}

/// Starts looking for cameras, once. Gives what tells of each change.
pub fn start() -> Option<Receiver<()>> {
    static START: Once = Once::new();
    let mut changes = None;
    START.call_once(|| {
        let (sender, receiver) = async_channel::bounded(1);
        state().changed = Some(sender);
        changes = Some(receiver);
        unsafe {
            let delegate: Id = msg_send![delegate_class(), new];
            let browser: Id = msg_send![class!(ICDeviceBrowser), new];
            // Both are kept for the app's life.
            let _: () = msg_send![browser, setDelegate: delegate];
            let _: () = msg_send![browser, setBrowsedDeviceTypeMask: LOCAL_CAMERAS];
            let _: () = msg_send![browser, start];
        }
    });
    changes
}

pub fn connected() -> Vec<Connected> {
    state().devices.iter().map(|d| Connected { id: d.object.id() as usize, name: d.name.clone() }).collect()
}

/// Asks for a camera's photographs. On the main thread.
pub fn open(id: usize) -> Receiver<Opened> {
    let (sender, receiver) = async_channel::bounded(1);
    let device = {
        let mut state = state();
        let Some(device) = state.devices.iter_mut().find(|d| d.object.id() as usize == id) else {
            let _ = sender.try_send(Err("The camera was disconnected.".into()));
            return receiver;
        };
        if let Some(catalog) = device.catalog.upgrade() {
            let _ = sender.try_send(Ok(catalog));
            return receiver;
        }
        // Already on its way: whoever asked first has gone.
        if device.opening.is_some() {
            device.opening = Some(sender);
            return receiver;
        }
        device.object.clone()
    };
    // Not under the lock: the delegate may be called from inside these.
    unsafe {
        let locked: BOOL = msg_send![device.id(), isAccessRestrictedAppleDevice];
        if locked != NO {
            let _ = sender.try_send(Err("Unlock the device, then choose it again.".into()));
            return receiver;
        }
    }
    let mut closing = false;
    if let Some(d) = state().devices.iter_mut().find(|d| d.object.id() == device.id()) {
        d.opening = Some(sender);
        closing = d.closing;
    }
    if !closing {
        let _: () = unsafe { msg_send![device.id(), requestOpenSession] };
    }
    receiver
}

impl Catalog {
    pub fn photos(&self) -> BTreeSet<PathBuf> {
        self.files.keys().cloned().collect()
    }

    pub fn is_gone(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }

    /// The day the camera wrote it, here. The import reads EXIF once it has
    /// the file; this is for the name shown before that.
    pub fn day(&self, photo: &Path) -> String {
        self.files.get(photo).map(|f| f.day.clone()).unwrap_or_default()
    }

    /// A JPEG about `pixels` across. On the main thread. Nothing comes when
    /// the camera has none.
    pub fn thumbnail(&self, photo: &Path, pixels: u32) -> Receiver<Vec<u8>> {
        let (sender, receiver) = async_channel::bounded(1);
        let Some(file) = self.files.get(photo).filter(|_| !self.is_gone()) else { return receiver };
        let done = RcBlock::new(move |data: *mut c_void, _error: *mut c_void| {
            if let Some(bytes) = bytes(data.cast()) {
                let _ = sender.try_send(bytes);
            }
            sender.close();
        });
        unsafe {
            let size: Id = msg_send![class!(NSNumber), numberWithUnsignedInt: pixels];
            let options: Id = msg_send![class!(NSDictionary), dictionaryWithObject: size forKey: ICImageSourceThumbnailMaxPixelSize];
            let _: () = msg_send![file.object.id(), requestThumbnailDataWithOptions: options completion: &*done];
        }
        receiver
    }
}

impl transfer::Camera for Catalog {
    fn signature(&self, photo: &Path) -> Option<Signature> {
        self.files.get(photo).map(|f| f.signature.clone())
    }

    fn fetch(&self, photo: &Path, to: &Path, cancel: &AtomicBool) -> Result<()> {
        let file = self.files.get(photo).context("Not on the camera any more.")?;
        let folder = to.parent().and_then(Path::to_str).context("The destination's name is not valid UTF-8.")?.to_owned();
        let name = to.file_name().and_then(|n| n.to_str()).context("The name is not valid UTF-8.")?.to_owned();
        let object = file.object.clone();
        let (sender, finished) = mpsc::channel();
        let (started, progress) = mpsc::channel();
        let abandoned = Arc::new(AtomicBool::new(false));
        let given_up = abandoned.clone();
        on_main(move || {
            if given_up.load(Ordering::Relaxed) {
                return;
            }
            let done = RcBlock::new(move |_name: *mut c_void, error: *mut c_void| {
                let _ = sender.send(error_text(error.cast()));
            });
            unsafe {
                let folder: Id = msg_send![class!(NSURL), fileURLWithPath: ns_string(&folder) isDirectory: YES];
                let options: Id = msg_send![class!(NSMutableDictionary), dictionary];
                let _: () = msg_send![options, setObject: folder forKey: ICDownloadsDirectoryURL];
                let _: () = msg_send![options, setObject: ns_string(&name) forKey: ICSaveAsFilename];
                let progress: Id = msg_send![object.id(), requestDownloadWithOptions: options completion: &*done];
                if !progress.is_null() {
                    let _ = started.send(Kept::new(progress));
                }
            }
        });
        let give_up = |why: &'static str| {
            abandoned.store(true, Ordering::Relaxed);
            // `NSProgress` may be cancelled from any thread.
            if let Ok(progress) = progress.try_recv() {
                let _: () = unsafe { msg_send![progress.id(), cancel] };
                let _ = finished.recv_timeout(LET_GO);
            }
            anyhow!(why)
        };
        loop {
            match finished.recv_timeout(CHECK_EVERY) {
                Ok(None) => break,
                Ok(Some(error)) => return Err(anyhow!(error)),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("The camera stopped answering."),
                Err(mpsc::RecvTimeoutError::Timeout) if cancel.load(Ordering::Relaxed) => return Err(give_up("Cancelled.")),
                Err(mpsc::RecvTimeoutError::Timeout) if self.is_gone() => return Err(give_up("The camera was disconnected.")),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        std::fs::File::options().write(true).open(to)?.set_modified(file.modified)?;
        Ok(())
    }
}

impl Drop for Catalog {
    fn drop(&mut self) {
        // `is_gone` is also how `removed`, which holds the lock, gets past.
        if !self.is_gone() {
            let device = self.device.clone();
            if let Some(d) = state().devices.iter_mut().find(|d| d.object.id() == device.id()) {
                d.closing = true;
            }
            on_main(move || {
                let _: () = unsafe { msg_send![device.id(), requestCloseSession] };
            });
        }
    }
}

/// Runs `work` on the main thread soon.
fn on_main(work: impl FnOnce() + Send + 'static) {
    extern "C" fn run(context: *mut c_void) {
        let work = unsafe { Box::from_raw(context.cast::<Box<dyn FnOnce() + Send>>()) };
        work();
    }
    let work: Box<dyn FnOnce() + Send> = Box::new(work);
    unsafe { dispatch_async_f(&raw const _dispatch_main_q, Box::into_raw(Box::new(work)).cast(), run) }
}

fn ns_string(text: &str) -> Id {
    let text = CString::new(text).unwrap_or_default();
    unsafe { msg_send![class!(NSString), stringWithUTF8String: text.as_ptr()] }
}

fn rust_string(object: Id) -> Option<String> {
    if object.is_null() {
        return None;
    }
    let text: *const c_char = unsafe { msg_send![object, UTF8String] };
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned())
}

fn error_text(error: Id) -> Option<String> {
    (!error.is_null()).then(|| rust_string(unsafe { msg_send![error, localizedDescription] }).unwrap_or_else(|| "The camera reported an error.".into()))
}

fn bytes(data: Id) -> Option<Vec<u8>> {
    if data.is_null() {
        return None;
    }
    let (start, length): (*const u8, usize) = unsafe { (msg_send![data, bytes], msg_send![data, length]) };
    (!start.is_null() && length > 0).then(|| unsafe { std::slice::from_raw_parts(start, length) }.to_vec())
}

fn is(object: Id, class: &Class) -> bool {
    let yes: BOOL = unsafe { msg_send![object, isKindOfClass: class] };
    yes != NO
}

/// A name as one part of a path.
fn part(name: Option<String>) -> String {
    name.unwrap_or_default().replace('/', "-")
}

fn read_files(device: Id, camera: &str) -> BTreeMap<PathBuf, File> {
    let mut files = BTreeMap::new();
    unsafe {
        let media: Id = msg_send![device, mediaFiles];
        let count: usize = if media.is_null() { 0 } else { msg_send![media, count] };
        let zone: Id = msg_send![class!(NSTimeZone), localTimeZone];
        for i in 0..count {
            let object: Id = msg_send![media, objectAtIndex: i];
            let name = part(rust_string(msg_send![object, name]));
            if !is(object, class!(ICCameraFile)) || !negs_library::folder::is_photo(Path::new(&name)) {
                continue;
            }
            let date: Id = msg_send![object, modificationDate];
            let size: i64 = msg_send![object, fileSize];
            if date.is_null() || size <= 0 {
                continue;
            }
            let seconds: f64 = msg_send![date, timeIntervalSince1970];
            let offset: isize = msg_send![zone, secondsFromGMTForDate: date];
            let modified = SystemTime::UNIX_EPOCH + Duration::from_millis((seconds.max(0.) * 1000.).round() as u64);
            let mut folders = Vec::new();
            let mut folder: Id = msg_send![object, parentFolder];
            while !folder.is_null() {
                folders.push(part(rust_string(msg_send![folder, name])));
                folder = msg_send![folder, parentFolder];
            }
            let mut path = PathBuf::from(camera);
            path.extend(folders.iter().rev());
            // A camera with a card and its own memory can have a name twice.
            let mut place = path.join(&name);
            for n in 2.. {
                if !files.contains_key(&place) {
                    break;
                }
                place = path.join(format!("{n}")).join(&name);
            }
            let Some(signature) = Signature::new(&place, size as u64, modified) else { continue };
            let day = transfer::day_of(seconds as i64 + offset as i64);
            files.insert(place, File { object: Kept::new(object), signature, modified, day });
        }
    }
    files
}

fn removed(device: Id) {
    let mut state = state();
    if let Some(i) = state.devices.iter().position(|d| d.object.id() == device) {
        let device = state.devices.remove(i);
        if let Some(opening) = &device.opening {
            let _ = opening.try_send(Err("The camera was disconnected.".into()));
        }
        let catalog = device.catalog.upgrade();
        if let Some(catalog) = &catalog {
            catalog.gone.store(true, Ordering::Relaxed);
        }
        if let Some(changed) = &state.changed {
            let _ = changed.try_send(());
        }
    }
}

fn answer(device: Id, opened: impl FnOnce(&str) -> Opened) {
    let Some((sender, name)) =
        state().devices.iter_mut().find(|d| d.object.id() == device).and_then(|d| Some((d.opening.take()?, d.name.clone())))
    else {
        return;
    };
    let opened = opened(&name);
    if let Ok(catalog) = &opened
        && let Some(d) = state().devices.iter_mut().find(|d| d.object.id() == device)
    {
        d.catalog = Arc::downgrade(catalog);
    }
    let _ = sender.try_send(opened);
}

extern "C" fn did_add(this: &Object, _: Sel, _browser: Id, device: Id, _more: BOOL) {
    if !is(device, class!(ICCameraDevice)) {
        return;
    }
    let name = part(rust_string(unsafe { msg_send![device, name] }));
    let _: () = unsafe { msg_send![device, setDelegate: this] };
    let mut state = state();
    if state.devices.iter().all(|d| d.object.id() != device) {
        let name = if name.is_empty() { "Camera".into() } else { name };
        state.devices.push(Device { object: Kept::new(device), name, opening: None, closing: false, catalog: Weak::new() });
    }
    if let Some(changed) = &state.changed {
        let _ = changed.try_send(());
    }
}

extern "C" fn browser_did_remove(_: &Object, _: Sel, _browser: Id, device: Id, _more: BOOL) {
    removed(device);
}

extern "C" fn did_remove(_: &Object, _: Sel, device: Id) {
    removed(device);
}

extern "C" fn did_open(_: &Object, _: Sel, device: Id, error: Id) {
    if let Some(error) = error_text(error) {
        answer(device, |_| Err(error));
    }
}

extern "C" fn did_close(_: &Object, _: Sel, device: Id, _error: Id) {
    let mut again = false;
    // Held past the lock: its drop takes the lock too.
    let mut catalog = None;
    if let Some(d) = state().devices.iter_mut().find(|d| d.object.id() == device) {
        again = d.opening.is_some();
        if !std::mem::take(&mut d.closing) {
            // The camera ended it by itself.
            catalog = d.catalog.upgrade();
        }
    }
    if let Some(catalog) = catalog {
        catalog.gone.store(true, Ordering::Relaxed);
        if let Some(changed) = &state().changed {
            let _ = changed.try_send(());
        }
    }
    if again {
        let _: () = unsafe { msg_send![device, requestOpenSession] };
    }
}

extern "C" fn did_become_ready(_: &Object, _: Sel, device: Id) {
    answer(device, |name| Ok(Arc::new(Catalog { device: Kept::new(device), files: read_files(device, name), gone: AtomicBool::new(false) })));
}

// The protocol requires these.
extern "C" fn ignore_one(_: &Object, _: Sel, _: Id) {}
extern "C" fn ignore_two(_: &Object, _: Sel, _: Id, _: Id) {}
extern "C" fn ignore_four(_: &Object, _: Sel, _: Id, _: Id, _: Id, _: Id) {}

fn delegate_class() -> &'static Class {
    let mut class = ClassDecl::new("NegsCameraDelegate", class!(NSObject)).expect("registered once");
    unsafe {
        class.add_method(sel!(deviceBrowser:didAddDevice:moreComing:), did_add as extern "C" fn(&Object, Sel, Id, Id, BOOL));
        class.add_method(sel!(deviceBrowser:didRemoveDevice:moreGoing:), browser_did_remove as extern "C" fn(&Object, Sel, Id, Id, BOOL));
        class.add_method(sel!(didRemoveDevice:), did_remove as extern "C" fn(&Object, Sel, Id));
        class.add_method(sel!(device:didOpenSessionWithError:), did_open as extern "C" fn(&Object, Sel, Id, Id));
        class.add_method(sel!(device:didCloseSessionWithError:), did_close as extern "C" fn(&Object, Sel, Id, Id));
        class.add_method(sel!(deviceDidBecomeReadyWithCompleteContentCatalog:), did_become_ready as extern "C" fn(&Object, Sel, Id));
        for name in [
            sel!(cameraDeviceDidChangeCapability:),
            sel!(cameraDeviceDidRemoveAccessRestriction:),
            sel!(cameraDeviceDidEnableAccessRestriction:),
        ] {
            class.add_method(name, ignore_one as extern "C" fn(&Object, Sel, Id));
        }
        for name in [
            sel!(cameraDevice:didAddItems:),
            sel!(cameraDevice:didRemoveItems:),
            sel!(cameraDevice:didRenameItems:),
            sel!(cameraDevice:didReceivePTPEvent:),
        ] {
            class.add_method(name, ignore_two as extern "C" fn(&Object, Sel, Id, Id));
        }
        for name in [sel!(cameraDevice:didReceiveThumbnail:forItem:error:), sel!(cameraDevice:didReceiveMetadata:forItem:error:)] {
            class.add_method(name, ignore_four as extern "C" fn(&Object, Sel, Id, Id, Id, Id));
        }
    }
    class.register()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_is_called_with_what_macos_gives_it() {
        let (sender, given) = mpsc::channel();
        let each = RcBlock::new(move |key: *mut c_void, value: *mut c_void, _stop: *mut c_void| {
            let _ = sender.send((rust_string(key.cast()), rust_string(value.cast())));
        });
        unsafe {
            let pair: Id = msg_send![class!(NSDictionary), dictionaryWithObject: ns_string("GR") forKey: ns_string("camera")];
            let _: () = msg_send![pair, enumerateKeysAndObjectsUsingBlock: &*each];
        }
        assert_eq!(given.try_recv(), Ok((Some("camera".into()), Some("GR".into()))));
    }
}
