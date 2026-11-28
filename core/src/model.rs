//! The queue: what runs, what waits, what ended, and the questions asked while
//! adding operations. A front end only shows this and passes the answers back.
use crate::clash::{self, Clash, Item};
use crate::engine::{Decision, Job, Mode, Queue};
use crate::existing;
use crate::po::Catalog;
use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

/// "Apply to all" answers, shared by the operations of one selection.
#[derive(Default)]
pub struct Answers {
    file: Cell<Option<Decision>>,
    folder: Cell<Option<Decision>>,
}

impl Answers {
    fn kept(&self, folder: bool) -> &Cell<Option<Decision>> {
        if folder { &self.folder } else { &self.file }
    }
}

/// A copy or move of one item, running or waiting.
#[derive(Clone)]
pub struct Task {
    pub id: u64,
    pub mode: Mode,
    pub source: PathBuf,
    pub dest: PathBuf,
    items: Vec<Item>,
    answers: Rc<Answers>,
    /// Answer given while queueing, for the item that already existed then:
    /// (is a folder, decision).
    preset: Option<(bool, Decision)>,
}

impl Task {
    pub fn name(&self) -> String {
        file_name(&self.source)
    }

    pub fn dest_name(&self) -> String {
        let n = file_name(&self.dest);
        if n.is_empty() { self.dest.display().to_string() } else { n }
    }

    /// Title while running.
    pub fn running_title(&self, t: &Catalog) -> String {
        let args = [("name", self.name()), ("dest", self.dest_name())];
        match self.mode {
            Mode::Copy => t.trf("Copying “{name}” to “{dest}”", &args),
            Mode::Move => t.trf("Moving “{name}” to “{dest}”", &args),
        }
    }

    /// Title in the list.
    pub fn list_title(&self, t: &Catalog) -> String {
        let args = [("name", self.name()), ("dest", self.dest_name())];
        match self.mode {
            Mode::Copy => t.trf("Copy “{name}” to “{dest}”", &args),
            Mode::Move => t.trf("Move “{name}” to “{dest}”", &args),
        }
    }

    /// What the engine needs to run this task.
    pub fn job(&self, t: &Catalog) -> Job {
        let queue = Queue::new();
        queue.add(vec![self.source.clone()]);
        Job {
            queue,
            dest: self.dest.clone(),
            mode: self.mode,
            copy_label: t.tr("copy"),
            msg_inside: t.tr("the destination is inside the source folder"),
            msg_is_dir: t.tr("a folder with this name already exists"),
            msg_changed: t.tr("the file changed while it was being copied: the original was kept"),
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub struct Finished {
    pub mode: Mode,
    pub source: PathBuf,
    pub dest: PathBuf,
    pub errors: Vec<String>,
    pub cancelled: bool,
}

/// What adding a selection needs next.
pub enum Step {
    /// The item overlaps a queued operation: queue it anyway?
    Overlap { clash: Clash, operation: String, active: bool },
    /// The destination already has this item: what to do?
    Existing { name: String, folder: bool },
    Done,
}

/// A selection being added, one operation per item.
pub struct Adding {
    mode: Mode,
    dest: PathBuf,
    sources: VecDeque<PathBuf>,
    answers: Rc<Answers>,
    /// The user already agreed to queue the first item despite an overlap.
    overlap_ok: bool,
}

#[derive(Default)]
pub struct Scheduler {
    pub running: Option<Task>,
    pub pending: VecDeque<Task>,
    pub finished: Vec<Finished>,
    next_id: u64,
}

impl Scheduler {
    pub fn add(&self, mode: Mode, dest: PathBuf, sources: Vec<PathBuf>) -> Adding {
        Adding {
            mode,
            dest,
            sources: sources.into(),
            answers: Rc::default(),
            overlap_ok: false,
        }
    }

    /// Queues items until a question comes up or none are left.
    pub fn step(&mut self, adding: &mut Adding, t: &Catalog) -> Step {
        while let Some(source) = adding.sources.front().cloned() {
            let items = clash::items(std::slice::from_ref(&source), &adding.dest);
            if !adding.overlap_ok {
                let found = self
                    .running
                    .iter()
                    .map(|task| (task, true))
                    .chain(self.pending.iter().map(|task| (task, false)))
                    .find_map(|(task, active)| {
                        clash::find(&items, &task.items)
                            .map(|clash| (clash, task.list_title(t), active))
                    });
                if let Some((clash, operation, active)) = found {
                    return Step::Overlap { clash, operation, active };
                }
            }
            // Ask about an existing item now, not when its turn comes, so the
            // queue can then run unattended.
            let mut preset = None;
            if let Some((folder, name)) = existing(&source, &adding.dest) {
                match adding.answers.kept(folder).get() {
                    Some(d) => preset = Some((folder, d)),
                    None => return Step::Existing { name, folder },
                }
            }
            self.queue_front(adding, items, preset);
        }
        Step::Done
    }

    /// Answer to `Step::Overlap`.
    pub fn answer_overlap(&mut self, adding: &mut Adding, queue_anyway: bool) {
        if queue_anyway {
            adding.overlap_ok = true;
        } else {
            adding.sources.pop_front();
        }
    }

    /// Answer to `Step::Existing`.
    pub fn answer_existing(&mut self, adding: &mut Adding, folder: bool, d: Decision, all: bool) {
        if d == Decision::Cancel {
            adding.sources.clear();
            return;
        }
        if all {
            adding.answers.kept(folder).set(Some(d));
        }
        if d == Decision::Skip {
            adding.sources.pop_front();
            adding.overlap_ok = false;
        } else if let Some(source) = adding.sources.front() {
            let items = clash::items(std::slice::from_ref(source), &adding.dest);
            self.queue_front(adding, items, Some((folder, d)));
        }
    }

    fn queue_front(&mut self, adding: &mut Adding, items: Vec<Item>, preset: Option<(bool, Decision)>) {
        adding.overlap_ok = false;
        let Some(source) = adding.sources.pop_front() else {
            return;
        };
        // Skipping is answered before running: nothing to queue.
        if preset.is_some_and(|p| p.1 == Decision::Skip) {
            return;
        }
        self.next_id += 1;
        self.pending.push_back(Task {
            id: self.next_id,
            mode: adding.mode,
            source,
            dest: adding.dest.clone(),
            items,
            answers: adding.answers.clone(),
            preset,
        });
    }

    /// Starts the next waiting task, if nothing is running.
    pub fn start_next(&mut self) -> Option<&Task> {
        if self.running.is_some() {
            return None;
        }
        self.running = Some(self.pending.pop_front()?);
        self.running.as_ref()
    }

    /// The answer for a conflict met while running, if already known.
    pub fn known_answer(&mut self, folder: bool) -> Option<(Decision, bool)> {
        let task = self.running.as_mut()?;
        // The first conflict of that kind is the item asked about while queueing.
        if task.preset.is_some_and(|p| p.0 == folder) {
            return task.preset.take().map(|p| (p.1, false));
        }
        task.answers.kept(folder).get().map(|d| (d, true))
    }

    /// Remembers an answer the user gave while running.
    pub fn answered(&self, folder: bool, d: Decision, all: bool) {
        if all && d != Decision::Cancel {
            if let Some(task) = &self.running {
                task.answers.kept(folder).set(Some(d));
            }
        }
    }

    /// Moves a waiting task one place up (-1) or down (1).
    pub fn move_task(&mut self, id: u64, delta: isize) {
        let Some(i) = self.pending.iter().position(|x| x.id == id) else {
            return;
        };
        if let Some(j) = i.checked_add_signed(delta).filter(|&j| j < self.pending.len()) {
            self.pending.swap(i, j);
        }
    }

    pub fn remove(&mut self, id: u64) {
        self.pending.retain(|x| x.id != id);
    }

    pub fn finish(&mut self, errors: Vec<String>, cancelled: bool) {
        if let Some(task) = self.running.take() {
            self.finished.push(Finished {
                mode: task.mode,
                source: task.source,
                dest: task.dest,
                errors,
                cancelled,
            });
        }
    }
}

pub fn human_bytes(b: f64) -> String {
    const U: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut v = b;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{} B", v as u64)
    } else {
        format!("{:.1} {}", v, U[i])
    }
}

pub fn human_time(d: Duration, t: &Catalog) -> String {
    let s = d.as_secs();
    if s < 60 {
        t.trf("{s} s", &[("s", s.to_string())])
    } else if s < 3600 {
        t.trf("{m} min {s} s", &[("m", (s / 60).to_string()), ("s", (s % 60).to_string())])
    } else {
        t.trf("{h} h {m} min", &[("h", (s / 3600).to_string()), ("m", ((s % 3600) / 60).to_string())])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn asks_then_queues_one_operation_per_item() {
        let root = std::env::temp_dir().join(format!("ferry-model-{}", std::process::id()));
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        for n in ["a", "b", "c"] {
            fs::write(src.join(n), n).unwrap();
        }
        fs::write(dst.join("b"), "old").unwrap();
        fs::write(dst.join("c"), "old").unwrap();
        let t = Catalog::default();
        let mut s = Scheduler::default();
        let all = vec![src.join("a"), src.join("b"), src.join("c")];

        let mut adding = s.add(Mode::Copy, dst.clone(), all);
        let Step::Existing { name, folder } = s.step(&mut adding, &t) else {
            panic!("b exists");
        };
        assert_eq!((name.as_str(), folder), ("b", false));
        s.answer_existing(&mut adding, folder, Decision::Replace, true);
        assert!(matches!(s.step(&mut adding, &t), Step::Done), "c uses the same answer");
        assert_eq!(s.pending.len(), 3);

        assert_eq!(s.start_next().unwrap().name(), "a");
        assert!(s.start_next().is_none(), "one at a time");
        assert_eq!(s.known_answer(false), Some((Decision::Replace, true)));

        // the same item again overlaps; declining leaves the queue alone
        let mut again = s.add(Mode::Copy, dst.clone(), vec![src.join("a")]);
        assert!(matches!(s.step(&mut again, &t), Step::Overlap { active: true, .. }));
        s.answer_overlap(&mut again, false);
        assert!(matches!(s.step(&mut again, &t), Step::Done));
        assert_eq!(s.pending.len(), 2);

        let last = s.pending[1].id;
        s.move_task(last, -1);
        assert_eq!(s.pending[0].name(), "c");
        s.remove(last);
        assert_eq!(s.pending.len(), 1);
        s.finish(Vec::new(), false);
        assert_eq!(s.finished.len(), 1);
        assert_eq!(s.start_next().unwrap().name(), "b");
        assert_eq!(s.known_answer(false), Some((Decision::Replace, false)), "asked when queued");
        fs::remove_dir_all(root).unwrap();
    }
}
