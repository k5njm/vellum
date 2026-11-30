use crate::markdown::Document;
use std::time::{Duration, Instant};

const MAX_HISTORY: usize = 150;
const COALESCE_WINDOW: Duration = Duration::from_millis(650);

#[derive(Clone)]
pub struct Snapshot {
    pub doc: Document,
    pub active_block: Option<usize>,
}

pub struct UndoHistory {
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    last_typing_push: Option<Instant>,
}

impl UndoHistory {
    pub fn new() -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_typing_push: None,
        }
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_typing_push = None;
    }

    /// Records a snapshot before a discrete structural edit (always starts a new undo step).
    pub fn push_structural(&mut self, doc: &Document, active_block: Option<usize>) {
        self.last_typing_push = None;
        self.push_inner(doc, active_block);
    }

    /// Records a snapshot for continuous typing, coalescing edits within `COALESCE_WINDOW`.
    pub fn push_typing(&mut self, doc: &Document, active_block: Option<usize>) {
        let now = Instant::now();
        if let Some(last) = self.last_typing_push {
            if now.duration_since(last) < COALESCE_WINDOW {
                self.last_typing_push = Some(now);
                return;
            }
        }
        self.last_typing_push = Some(now);
        self.push_inner(doc, active_block);
    }

    fn push_inner(&mut self, doc: &Document, active_block: Option<usize>) {
        if self.undo_stack.len() >= MAX_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(Snapshot {
            doc: doc.clone(),
            active_block,
        });
        self.redo_stack.clear();
    }

    pub fn undo(&mut self, current_doc: &Document, active_block: Option<usize>) -> Option<Snapshot> {
        let prev = self.undo_stack.pop()?;
        self.redo_stack.push(Snapshot {
            doc: current_doc.clone(),
            active_block,
        });
        self.last_typing_push = None;
        Some(prev)
    }

    pub fn redo(&mut self, current_doc: &Document, active_block: Option<usize>) -> Option<Snapshot> {
        let next = self.redo_stack.pop()?;
        self.undo_stack.push(Snapshot {
            doc: current_doc.clone(),
            active_block,
        });
        self.last_typing_push = None;
        Some(next)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }
}
