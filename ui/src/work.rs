//! Whatever takes a while: pulls, copies, Compose commands, cleaning up. It belongs to the app and not to the
//! window, so leaving a screen or closing the window doesn't end it. Each job runs on a thread of its own.
use crate::docker::{Cancel, Fault};
use crate::run::Spec;
use futures::channel::{mpsc, oneshot};
use futures::{FutureExt, StreamExt};
use gpui::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often a job's progress may be drawn.
const REDRAW: Duration = Duration::from_millis(120);
/// How many finished jobs are kept to look back on.
const KEEP: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stage {
    Waiting,
    Working,
    Done,
    Failed,
}

/// One piece of a job, like a layer of an image or a container of a project.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub name: String,
    pub text: String,
    pub stage: Stage,
    pub done: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub note: String,
    /// From 0 to 1, or None while nobody can tell.
    pub fraction: Option<f32>,
    pub parts: Vec<Part>,
}

/// What helps against a problem, as a button.
#[derive(Clone, Debug, PartialEq)]
pub enum Remedy {
    /// A command for the terminal.
    Copy(String),
    /// A web page.
    Open(String),
    /// Pull the same image for Intel processors.
    Intel,
    CleanUp,
}

/// Something that went wrong, in words that say what and what to do.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub title: String,
    pub hint: String,
    pub remedy: Option<Remedy>,
}

impl Problem {
    pub fn new(title: impl Into<String>, hint: impl Into<String>) -> Problem {
        Problem { title: title.into(), hint: hint.into(), remedy: None }
    }

    pub fn remedy(self, remedy: Remedy) -> Problem {
        Problem { remedy: Some(remedy), ..self }
    }
}

/// What came of a job, in a few words, and what to show now, if that's something else than the job was about.
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    pub words: String,
    pub made: Option<About>,
}

impl From<String> for Done {
    fn from(words: String) -> Done {
        Done { words, made: None }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Running,
    Done(Done),
    Failed(Problem),
    Canceled,
}

/// What a job is about, so its row can lead there.
#[derive(Clone, Debug, PartialEq)]
pub enum About {
    /// An image's name, and the processor asked for.
    Pull { image: String, platform: Option<&'static str> },
    Run(Box<Spec>),
    Image(String),
    /// By its ID, which stays when the name changes.
    Container(String),
    Project(String),
    Volume(String),
    /// Files on their way in or out of a container or volume, by its name.
    Files(String),
    CleanUp,
}

pub struct Job {
    pub id: u64,
    pub about: About,
    /// "Pulling postgres:18", while it runs.
    pub title: SharedString,
    pub progress: Progress,
    pub state: State,
    cancel: Cancel,
}

impl Job {
    pub fn running(&self) -> bool {
        self.state == State::Running
    }
}

/// What a job's thread uses to say how far it is.
#[derive(Clone)]
pub struct Report {
    progress: Arc<Mutex<Progress>>,
    tell: mpsc::UnboundedSender<()>,
    pub cancel: Cancel,
}

impl Report {
    pub fn set(&self, progress: Progress) {
        *self.progress.lock().unwrap() = progress;
        let _ = self.tell.unbounded_send(());
    }

    pub fn note(&self, note: impl Into<String>) {
        let now = self.progress.lock().unwrap().clone();
        self.set(Progress { note: note.into(), ..now });
    }
}

/// How a job ends: what came of it, or what went wrong.
pub type Outcome = Result<Done, Problem>;

/// A job has ended, whichever way.
pub struct Ended(pub u64);

#[derive(Default)]
pub struct Work {
    pub jobs: Vec<Job>,
    next: u64,
}

impl EventEmitter<Ended> for Work {}

struct Shared(Entity<Work>);

impl Global for Shared {}

impl Work {
    pub fn shared(cx: &mut App) -> Entity<Work> {
        if !cx.has_global::<Shared>() {
            let work = cx.new(|_| Work::default());
            cx.set_global(Shared(work));
        }
        cx.global::<Shared>().0.clone()
    }

    pub fn job(&self, id: u64) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }

    pub fn running(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter().filter(|j| j.running())
    }

    /// The job that is doing this right now.
    pub fn doing(&self, about: &About) -> Option<&Job> {
        self.running().find(|j| j.about == *about)
    }

    pub fn cancel(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(j) = self.jobs.iter_mut().find(|j| j.id == id && j.running()) else { return };
        j.progress.note = "Stopping".into();
        // Cutting connections can wait for whoever holds them, so not on this thread.
        let cancel = j.cancel.clone();
        std::thread::spawn(move || cancel.cancel());
        cx.notify();
    }

    /// Takes a finished job off the list.
    pub fn forget(&mut self, id: u64, cx: &mut Context<Self>) {
        self.jobs.retain(|j| j.id != id || j.running());
        cx.notify();
    }

    pub fn forget_finished(&mut self, cx: &mut Context<Self>) {
        self.jobs.retain(Job::running);
        cx.notify();
    }

    /// Starts `run` on a thread and follows it. Returns the job's number.
    pub fn start(&mut self, about: About, title: impl Into<SharedString>, cx: &mut Context<Self>, run: impl FnOnce(&Report) -> Outcome + Send + 'static) -> u64 {
        let id = self.next;
        self.next += 1;
        // A new try replaces what became of the last one.
        self.jobs.retain(|j| j.about != about || j.running());
        let finished = self.jobs.iter().filter(|j| !j.running()).count();
        if finished > KEEP {
            if let Some(oldest) = self.jobs.iter().position(|j| !j.running()) {
                self.jobs.remove(oldest);
            }
        }
        let (tell, mut told) = mpsc::unbounded();
        let (ended, end) = oneshot::channel();
        let report = Report { progress: Default::default(), tell, cancel: Cancel::default() };
        let (progress, cancel) = (report.progress.clone(), report.cancel.clone());
        self.jobs.push(Job { id, about, title: title.into(), progress: Progress::default(), state: State::Running, cancel: cancel.clone() });
        cx.notify();
        std::thread::spawn(move || {
            let _ = ended.send(run(&report));
        });
        cx.spawn(async move |this, cx| {
            // Ends when the thread does, and lets go of its end.
            while told.next().await.is_some() {
                // What's newest says it all, however often it changed meanwhile.
                while let Some(Some(())) = told.next().now_or_never() {}
                let now = progress.lock().unwrap().clone();
                let _ = this.update(cx, |w, cx| {
                    if let Some(j) = w.jobs.iter_mut().find(|j| j.id == id && !j.cancel.canceled() && j.progress != now) {
                        j.progress = now;
                        cx.notify();
                    }
                });
                cx.background_executor().timer(REDRAW).await;
            }
            // A thread that died has sent nothing.
            let outcome = end.await.unwrap_or_else(|_| Err(Problem::new("That stopped unexpectedly", "Try again.")));
            let _ = this.update(cx, |w, cx| {
                if let Some(j) = w.jobs.iter_mut().find(|j| j.id == id) {
                    j.state = match outcome {
                        Ok(what) => State::Done(what),
                        Err(_) if cancel.canceled() => State::Canceled,
                        Err(p) => State::Failed(p),
                    };
                    cx.emit(Ended(id));
                    cx.notify();
                }
            });
        })
        .detach();
        id
    }
}

impl From<Fault> for Problem {
    fn from(f: Fault) -> Problem {
        match f {
            Fault::Off => Problem::new("Firdock isn't running", "Start it, then try again."),
            Fault::Canceled => Problem::new("Canceled", ""),
            Fault::Refused { message, .. } => Problem::new("Docker couldn't do that", sentence(&message)),
            Fault::Broken(why) => Problem::new("That stopped on the way", sentence(&why)),
        }
    }
}

/// Docker's messages as a sentence of ours: "conflict: x is in use" becomes "Conflict: x is in use."
pub fn sentence(s: &str) -> String {
    let s = s.trim().trim_start_matches("Error response from daemon: ");
    let mut c = s.chars();
    let start = c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default();
    if start.is_empty() || start.ends_with(['.', '!', '?']) { start } else { start + "." }
}

/// "8 s", "3 min", "2 h".
pub fn duration(secs: u64) -> String {
    match secs {
        0..=99 => format!("{secs} s"),
        100..=5999 => format!("{} min", (secs + 30) / 60),
        _ => format!("{} h", (secs + 1800) / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn words() {
        assert_eq!((duration(8), duration(100), duration(7200)), ("8 s".into(), "2 min".into(), "2 h".into()));
        assert_eq!(sentence("Error response from daemon: port is already allocated"), "Port is already allocated.");
        assert_eq!((sentence(""), sentence("Done.")), (String::new(), "Done.".into()));
    }

    fn finish(app: &mut TestAppContext, work: &Entity<Work>, id: u64) -> State {
        for _ in 0..200 {
            app.run_until_parked();
            app.executor().advance_clock(REDRAW);
            let state = work.read_with(app, |w, _| w.job(id).unwrap().state.clone());
            if state != State::Running {
                return state;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        State::Running
    }

    #[::core::prelude::v1::test]
    fn jobs_run_fail_and_can_be_canceled() {
        let mut app = TestAppContext::single();
        app.executor().allow_parking();
        let work = app.update(Work::shared);
        let start = |app: &mut TestAppContext, name: &str, run: Box<dyn FnOnce(&Report) -> Outcome + Send>| {
            work.update(app, |w, cx| w.start(About::Image(name.into()), name.to_string(), cx, run))
        };
        let good = start(&mut app, "a", Box::new(|r| {
            r.note("half");
            Ok("Here".to_string().into())
        }));
        assert_eq!(finish(&mut app, &work, good), State::Done("Here".to_string().into()));
        let bad = start(&mut app, "b", Box::new(|_| Err(Problem::new("No", "Try"))));
        assert_eq!(finish(&mut app, &work, bad), State::Failed(Problem::new("No", "Try")));
        let died = start(&mut app, "c", Box::new(|_| panic!("a job's own mistake")));
        assert!(matches!(finish(&mut app, &work, died), State::Failed(_)));
        let endless = start(&mut app, "d", Box::new(|r| {
            let (cut, wait) = std::sync::mpsc::channel();
            let _armed = r.cancel.on_cancel(move || cut.send(()).unwrap());
            wait.recv().unwrap();
            Err(Fault::Canceled.into())
        }));
        work.update(&mut app, |w, cx| w.cancel(endless, cx));
        assert_eq!(finish(&mut app, &work, endless), State::Canceled);
        // The same thing again takes the old result's place. What still runs can't be forgotten.
        let again = start(&mut app, "b", Box::new(|r| {
            while !r.cancel.canceled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(String::new().into())
        }));
        work.update(&mut app, |w, cx| {
            assert!(w.job(bad).is_none());
            w.forget_finished(cx);
            assert_eq!(w.jobs.iter().map(|j| j.id).collect::<Vec<_>>(), [again]);
            assert!(w.doing(&About::Image("b".into())).is_some());
            w.cancel(again, cx);
        });
        finish(&mut app, &work, again);
    }
}
