// SPDX-License-Identifier: AGPL-3.0-or-later
//! Two requests macOS sends to the application object, which winit 0.30 does not pass on:
//! opening files (a double click in Finder, a drop on the Dock icon) and quitting (Cmd+Q, the
//! Dock menu, logging out), which would otherwise end the app without asking about unsaved work.
//!
//! winit owns the application delegate and insists on its class, so the delegate is turned into
//! an instance of a **subclass** with the two methods added. That has to happen before macOS hands
//! over the files the app was started with, hence the "will finish launching" notification: by
//! then winit has set its delegate, and the files come right after.

use std::ffi::CStr;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard};

use block2::RcBlock;
use objc2::runtime::{AnyObject, ClassBuilder, NSObject, Sel};
use objc2::{sel, MainThreadMarker};
use objc2_app_kit::{
    NSApplication, NSApplicationTerminateReply, NSApplicationWillFinishLaunchingNotification,
};
use objc2_foundation::{
    ns_string, NSArray, NSDictionary, NSNotification, NSNotificationCenter, NSUserDefaults, NSURL,
};

const DELEGATE: &CStr = c"OniSlicerApplicationDelegate";

/// What the system asked for and the app has not picked up yet.
struct Inbox {
    files: Vec<PathBuf>,
    quit: bool,
    /// Whether quitting now would lose something, as of the last frame.
    unsaved: bool,
    ctx: Option<egui::Context>,
}

static INBOX: Mutex<Inbox> = Mutex::new(Inbox {
    files: Vec::new(),
    quit: false,
    unsaved: false,
    ctx: None,
});

fn inbox() -> MutexGuard<'static, Inbox> {
    INBOX.lock().unwrap_or_else(|e| e.into_inner())
}

/// Call once on the main thread, before the event loop runs.
pub fn listen() {
    // Otherwise files on the command line arrive twice: in the arguments and as a request.
    let value: &AnyObject = ns_string!("NO");
    let defaults =
        NSDictionary::from_slices(&[ns_string!("NSTreatUnknownArgumentsAsOpen")], &[value]);
    // SAFETY: a string is a valid default.
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };

    let extend = RcBlock::new(|_: NonNull<NSNotification>| extend_delegate());
    // SAFETY: the block captures nothing, and without a queue it runs where the notification is
    // posted, which is the main thread. The observer is meant to live as long as the app.
    let observer = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationWillFinishLaunchingNotification),
            None,
            None,
            &extend,
        )
    };
    std::mem::forget(observer);
}

/// The files asked for since the last call, and whether to quit.
pub fn take() -> (Vec<PathBuf>, bool) {
    let mut inbox = inbox();
    (
        std::mem::take(&mut inbox.files),
        std::mem::take(&mut inbox.quit),
    )
}

/// Requests from now on wake this window.
pub fn wake(ctx: &egui::Context) {
    inbox().ctx = Some(ctx.clone());
}

pub fn set_unsaved(unsaved: bool) {
    inbox().unsaved = unsaved;
}

fn extend_delegate() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(delegate) = NSApplication::sharedApplication(mtm).delegate() else {
        return log::warn!("no application delegate: files from Finder will not open");
    };
    let delegate: &AnyObject = delegate.as_ref();
    let Some(mut class) = ClassBuilder::new(DELEGATE, delegate.class()) else {
        return;
    };
    // SAFETY: the signatures are those of NSApplicationDelegate, and winit's class implements
    // neither method. The subclass adds no instance variables, so an instance of winit's class is
    // a valid instance of it.
    unsafe {
        class.add_method(
            sel!(application:openURLs:),
            open_urls as extern "C-unwind" fn(_, _, _, _),
        );
        class.add_method(
            sel!(applicationShouldTerminate:),
            should_terminate as extern "C-unwind" fn(_, _, _) -> _,
        );
        AnyObject::set_class(delegate, class.register());
    }
}

/// Runs in the middle of the event loop, so it only takes a note.
extern "C-unwind" fn open_urls(_: &NSObject, _: Sel, _: &NSApplication, urls: &NSArray<NSURL>) {
    let ctx = {
        let mut inbox = inbox();
        inbox
            .files
            .extend(urls.iter().filter_map(|u| u.to_file_path()));
        inbox.ctx.clone()
    };
    if let Some(ctx) = ctx {
        ctx.request_repaint();
    }
}

/// With nothing to lose the app may go at once, so that logging out is not held up. Otherwise it
/// stays and goes through its own Quit, which asks.
extern "C-unwind" fn should_terminate(
    _: &NSObject,
    _: Sel,
    _: &NSApplication,
) -> NSApplicationTerminateReply {
    let ctx = {
        let mut inbox = inbox();
        if !inbox.unsaved {
            return NSApplicationTerminateReply::TerminateNow;
        }
        inbox.quit = true;
        log::info!("Asked to quit with unsaved work.");
        inbox.ctx.clone()
    };
    if let Some(ctx) = ctx {
        ctx.request_repaint();
    }
    NSApplicationTerminateReply::TerminateCancel
}
