//! One question that is answered in the background while the window stays usable.

use std::{sync::mpsc, thread};

use eframe::egui;

pub struct Job<T> {
    running: Option<mpsc::Receiver<Result<T, String>>>,
    pub answer: Option<Result<T, String>>,
}

impl<T> Default for Job<T> {
    fn default() -> Self {
        Self {
            running: None,
            answer: None,
        }
    }
}

impl<T: Send + 'static> Job<T> {
    pub fn start(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) {
        self.answer = None;
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        });
        self.running = Some(receiver);
    }

    /// Whether an answer is still to be taken in.
    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    pub fn fail(&mut self, problem: String) {
        self.running = None;
        self.answer = Some(Err(problem));
    }

    /// Takes in an answer that has arrived. Returns true while there is none yet.
    pub fn busy(&mut self) -> bool {
        let Some(receiver) = &self.running else {
            return false;
        };
        self.answer = match receiver.try_recv() {
            Ok(answer) => Some(answer),
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("Something went wrong. Try again.".into()))
            }
        };
        self.running = None;
        false
    }
}
