//! One-armed messenger to the desktop's notification service.
//!
//! The route is GApplication's own: `send_notification` hands the
//! message to the session, and Flatpak routes it through the desktop's
//! notification portal — no D-Bus talk-name of our own, no new
//! `finish-args`, and a sandbox that has no notification service simply
//! drops the message. The app must never look broken because nobody was
//! listening.

use gio::prelude::{ApplicationExt, IsA};

/// Fire a notification and forget it. Called from the main thread; the
/// plumbing is GApplication's own and does not block, so the weather
/// never waits on a desktop that might be busy.
///
/// `id` is the deduplication handle: sending twice under one id replaces
/// the first rather than stacking a second on the shelf.
pub fn send<A: IsA<gio::Application>>(app: &A, id: &str, summary: &str, body: &str) {
    let n = gio::Notification::new(summary);
    n.set_body(Some(body));
    // A promise about the weather arriving is exactly what high means;
    // it outranks a chat message but not the system's own warnings.
    n.set_priority(gio::NotificationPriority::High);
    // Clicking the promise should take you to the sky it describes.
    n.set_default_action("app.activate");
    app.send_notification(Some(id), &n);
}
