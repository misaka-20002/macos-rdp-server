//! The client's clipboard (MS-RDPECLIP). What it holds is in the client and in the desktop's agent; this passes on what
//! they say to each other, and answers for a desktop that isn't there.

use std::collections::HashSet;
use std::time::Duration;

use ironrdp_cliprdr::backend::{CliprdrBackend, CliprdrBackendFactory};
use ironrdp_server::{CliprdrServerFactory, ServerEvent, ServerEventSender};
use link::clipboard::Message;
use link::ToAgent;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;

use crate::devices::{Agent, Event};
use crate::hub::FromClient;
use crate::ToHub;

/// Makes the clipboard channel of a connection.
pub struct Factory {
    pub events: ToHub,
    pub to_client: Option<UnboundedSender<ServerEvent>>,
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        self.to_client = Some(sender);
    }
}

impl CliprdrBackendFactory for Factory {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        if let Some(sender) = &self.to_client {
            self.events.send(FromClient::Device(Event::HasClipboard(sender.clone())));
        }
        let events = self.events.clone();
        Box::new(clip::Forward(move |message, bytes| {
            events.send(FromClient::Device(Event::Clipboard(message, bytes)));
        }))
    }
}

impl CliprdrServerFactory for Factory {}

/// How long an answer to a desktop that is gone may take.
const LATE: Duration = Duration::from_secs(10);

/// Between the client and the desktop. Answers have no number, so that one which was meant for the desktop before has to
/// be found by counting.
#[derive(Default)]
pub struct Clipboard {
    client: Option<UnboundedSender<ServerEvent>>,
    /// The client's last [`Message::Copied`], as long as nothing was copied on a desktop since.
    copied: Option<Vec<u8>>,
    /// What the client waits for.
    asked: u32,
    asked_files: HashSet<u32>,
    /// What the desktop waits for.
    wanted: u32,
    wanted_files: HashSet<u32>,
    /// What desktops before were waiting for, and when the last of them left.
    late: u32,
    late_files: Vec<u32>,
    left: Option<Instant>,
}

impl Clipboard {
    pub fn opens(&mut self, client: UnboundedSender<ServerEvent>) {
        self.client = Some(client);
    }

    fn tell(&self, message: Message, bytes: Vec<u8>) {
        if let (Some(client), Some(message)) = (&self.client, clip::to_channel(message, bytes)) {
            let _ = client.send(ServerEvent::Clipboard(message));
        }
    }

    pub fn client_says(&mut self, message: Message, bytes: Vec<u8>, desktop: Option<&Agent>) {
        match message {
            Message::Copied => self.copied = Some(bytes.clone()),
            Message::Data { .. } | Message::Files { .. } => {
                self.forget_late();
                if self.late > 0 {
                    self.late -= 1;
                    return;
                }
                self.wanted = self.wanted.saturating_sub(1);
            }
            Message::FileData { stream, .. } => {
                self.forget_late();
                if let Some(late) = self.late_files.iter().position(|late| *late == stream) {
                    self.late_files.swap_remove(late);
                    return;
                }
                self.wanted_files.remove(&stream);
            }
            Message::Ask { .. } if desktop.is_none() => return self.tell(Message::Data { ok: false }, Vec::new()),
            Message::Ask { .. } => self.asked += 1,
            Message::AskFile { stream, .. } if desktop.is_none() => {
                return self.tell(Message::FileData { stream, ok: false }, Vec::new());
            }
            Message::AskFile { stream, .. } => drop(self.asked_files.insert(stream)),
            Message::Taken { .. } | Message::Lock { .. } | Message::Unlock { .. } | Message::Expired { .. } => {}
        }
        if let Some(desktop) = desktop {
            let _ = desktop.send((ToAgent::Clipboard(message), bytes));
        }
    }

    pub fn desktop_says(&mut self, message: Message, bytes: Vec<u8>) {
        match message {
            Message::Copied | Message::Files { .. } => self.copied = self.copied.take().map(|_| b"[]".to_vec()),
            Message::Ask { .. } => self.wanted += 1,
            Message::AskFile { stream, .. } => drop(self.wanted_files.insert(stream)),
            Message::Data { .. } if self.asked == 0 => return,
            Message::Data { .. } => self.asked -= 1,
            Message::FileData { stream, .. } if !self.asked_files.remove(&stream) => return,
            _ => {}
        }
        self.tell(message, bytes);
    }

    /// The desktop gets what the client has copied last.
    pub fn desktop_comes(&mut self, desktop: &Agent) {
        if let Some(copied) = &self.copied {
            let _ = desktop.send((ToAgent::Clipboard(Message::Copied), copied.clone()));
        }
    }

    pub fn desktop_goes(&mut self) {
        for _ in 0..std::mem::take(&mut self.asked) {
            self.tell(Message::Data { ok: false }, Vec::new());
        }
        for stream in std::mem::take(&mut self.asked_files) {
            self.tell(Message::FileData { stream, ok: false }, Vec::new());
        }
        self.forget_late();
        if self.wanted > 0 || !self.wanted_files.is_empty() {
            self.left = Some(Instant::now());
        }
        self.late += std::mem::take(&mut self.wanted);
        self.late_files.extend(self.wanted_files.drain());
    }

    /// Those that took too long don't come any more.
    fn forget_late(&mut self) {
        if self.left.take_if(|left| left.elapsed() >= LATE).is_some() {
            self.late = 0;
            self.late_files.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    use super::*;

    fn all<T>(from: &mut UnboundedReceiver<T>) -> Vec<T> {
        std::iter::from_fn(|| from.try_recv().ok()).collect()
    }

    fn sent(from: &mut UnboundedReceiver<ServerEvent>) -> Vec<(Message, Vec<u8>)> {
        all(from)
            .into_iter()
            .map(|event| match event {
                ServerEvent::Clipboard(message) => clip::outgoing(message).unwrap(),
                _ => panic!("not for the clipboard"),
            })
            .collect()
    }

    fn told(message: Message, bytes: &[u8]) -> (ToAgent, Vec<u8>) {
        (ToAgent::Clipboard(message), bytes.to_vec())
    }

    const ASK: Message = Message::Ask { format: 13 };
    const ASK_FILE: Message = Message::AskFile { stream: 4, index: 0, what: 1, position: 0, length: 8, lock: None };

    #[tokio::test(start_paused = true)]
    async fn a_desktop_gets_the_last_copy_and_only_its_own_answers() {
        let ((client, mut to_client), (ann, mut to_ann), (bob, mut to_bob)) =
            (unbounded_channel(), unbounded_channel(), unbounded_channel());
        let mut clipboard = Clipboard::default();
        clipboard.opens(client);
        clipboard.client_says(Message::Copied, b"[1]".to_vec(), None);
        // A page answers at once.
        clipboard.client_says(ASK, vec![], None);
        clipboard.client_says(ASK_FILE, vec![], None);
        let nothing = [(Message::Data { ok: false }, vec![]), (Message::FileData { stream: 4, ok: false }, vec![])];
        assert_eq!(sent(&mut to_client), nothing);

        clipboard.desktop_comes(&ann);
        assert_eq!(all(&mut to_ann), [told(Message::Copied, b"[1]")]);
        clipboard.desktop_says(ASK, vec![]);
        clipboard.desktop_says(ASK_FILE, vec![]);
        clipboard.client_says(ASK, vec![], Some(&ann));
        clipboard.client_says(ASK_FILE, vec![], Some(&ann));
        sent(&mut to_client);
        // The desktop goes before anyone has answered.
        clipboard.desktop_goes();
        assert_eq!(sent(&mut to_client), nothing);
        clipboard.desktop_comes(&bob);
        clipboard.desktop_says(ASK, vec![]);
        clipboard.desktop_says(ASK_FILE, vec![]);
        for answer in [1, 2] {
            clipboard.client_says(Message::Data { ok: true }, vec![answer], Some(&bob));
            clipboard.client_says(Message::FileData { stream: 4, ok: true }, vec![answer], Some(&bob));
        }
        let own = [
            told(Message::Copied, b"[1]"),
            told(Message::Data { ok: true }, &[2]),
            told(Message::FileData { stream: 4, ok: true }, &[2]),
        ];
        assert_eq!(all(&mut to_bob), own);
        // An answer that nobody waits for any more.
        sent(&mut to_client);
        clipboard.desktop_says(Message::Data { ok: true }, vec![9]);
        assert_eq!(sent(&mut to_client), []);
    }

    #[tokio::test(start_paused = true)]
    async fn answers_stay_late_over_several_desktops() {
        let ((client, _to_client), (ann, mut to_ann)) = (unbounded_channel(), unbounded_channel());
        let mut clipboard = Clipboard::default();
        clipboard.opens(client);
        let answer = |clipboard: &mut Clipboard, answer| {
            clipboard.client_says(Message::Data { ok: true }, vec![answer], Some(&ann));
            clipboard.client_says(Message::FileData { stream: 4, ok: true }, vec![answer], Some(&ann));
        };
        let own = |answer| {
            [told(Message::Data { ok: true }, &[answer]), told(Message::FileData { stream: 4, ok: true }, &[answer])]
        };
        // The second desktop asks too, and the third one doesn't.
        for asks in [true, true, false] {
            if asks {
                clipboard.desktop_says(ASK, vec![]);
                clipboard.desktop_says(ASK_FILE, vec![]);
            }
            clipboard.desktop_goes();
        }
        clipboard.desktop_says(ASK, vec![]);
        clipboard.desktop_says(ASK_FILE, vec![]);
        for number in [1, 2, 3] {
            answer(&mut clipboard, number);
        }
        assert_eq!(all(&mut to_ann), own(3));
        // One that never comes doesn't take the place of a later one.
        clipboard.desktop_says(ASK, vec![]);
        clipboard.desktop_says(ASK_FILE, vec![]);
        clipboard.desktop_goes();
        tokio::time::advance(LATE).await;
        clipboard.desktop_says(ASK, vec![]);
        clipboard.desktop_says(ASK_FILE, vec![]);
        answer(&mut clipboard, 4);
        assert_eq!(all(&mut to_ann), own(4));
    }

    #[tokio::test(start_paused = true)]
    async fn what_was_copied_on_a_desktop_replaces_the_client_s_copy() {
        let (ann, mut to_ann) = unbounded_channel();
        let mut clipboard = Clipboard::default();
        clipboard.desktop_comes(&ann);
        clipboard.desktop_goes();
        assert_eq!(all(&mut to_ann), []);
        clipboard.client_says(Message::Copied, b"[1]".to_vec(), Some(&ann));
        clipboard.desktop_says(Message::Copied, vec![]);
        all(&mut to_ann);
        clipboard.desktop_goes();
        clipboard.desktop_comes(&ann);
        assert_eq!(all(&mut to_ann), [told(Message::Copied, b"[]")]);
    }
}
