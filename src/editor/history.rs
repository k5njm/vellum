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
    last_typing_block: Option<usize>,
}

impl UndoHistory {
    pub fn new() -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_typing_push: None,
            last_typing_block: None,
        }
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.last_typing_push = None;
        self.last_typing_block = None;
    }

    /// Records a snapshot before a discrete structural edit (always starts a new undo step).
    pub fn push_structural(&mut self, doc: &Document, active_block: Option<usize>) {
        self.last_typing_push = None;
        self.last_typing_block = None;
        self.push_inner(doc, active_block);
    }

    /// Records a snapshot for continuous typing, coalescing edits within `COALESCE_WINDOW`
    /// only while remaining in the same block.
    pub fn push_typing(&mut self, doc: &Document, active_block: Option<usize>) {
        let now = Instant::now();
        if let Some(last) = self.last_typing_push {
            if now.duration_since(last) < COALESCE_WINDOW && self.last_typing_block == active_block
            {
                self.last_typing_push = Some(now);
                return;
            }
        }
        self.last_typing_push = Some(now);
        self.last_typing_block = active_block;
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
        self.last_typing_block = None;
        Some(prev)
    }

    pub fn redo(&mut self, current_doc: &Document, active_block: Option<usize>) -> Option<Snapshot> {
        let next = self.redo_stack.pop()?;
        self.undo_stack.push(Snapshot {
            doc: current_doc.clone(),
            active_block,
        });
        self.last_typing_push = None;
        self.last_typing_block = None;
        Some(next)
    }

    #[cfg(test)]
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_coalesces_within_same_block_but_splits_across_blocks() {
        let mut h = UndoHistory::new();
        let d1 = Document::from_markdown("a\n\nb");
        let d2 = Document::from_markdown("ab\n\nb");
        let d3 = Document::from_markdown("ab\n\nbc");

        h.push_typing(&d1, Some(0));
        h.push_typing(&d2, Some(0)); // coalesced
        assert_eq!(h.undo_len(), 1);

        h.push_typing(&d2, Some(1)); // different block -> new undo step
        assert_eq!(h.undo_len(), 2);

        let snap = h.undo(&d3, Some(1)).unwrap();
        assert_eq!(snap.active_block, Some(1));
        assert_eq!(h.undo_len(), 1);

        let redone = h.redo(&snap.doc, snap.active_block).unwrap();
        assert_eq!(redone.doc.to_markdown(), d3.to_markdown());
    }
}
