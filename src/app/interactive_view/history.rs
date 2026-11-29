//! History transactions and pending diff presentation after document changes.

use super::*;

impl InteractiveView {
    pub(in crate::app) fn apply_search_preview(
        &mut self,
        preview: &versus::SearchPreview,
    ) -> Result<u64, String> {
        let id = self.next_batch + 1;
        let mut prepared = Vec::new();
        let mut unique = std::collections::BTreeSet::new();
        for change in &preview.changes {
            let base = preview
                .bases
                .get(&change.path)
                .ok_or_else(|| "Replacement is missing a file snapshot.".to_owned())?;
            let key = base.identity_key();
            let existing_key = self.key_for(&change.path);
            if self.documents.contains_key(&existing_key) && existing_key != key {
                return Err(format!(
                    "{} now resolves to a different file. Reopen the workspace before replacing it.",
                    change.path.display()
                ));
            }
            if !unique.insert(key.clone()) {
                return Err(
                    "Replacement contains duplicate file identities. Run Find again.".into(),
                );
            }
            let existing = self.documents.get(&key);
            let mut document = existing
                .map(|entry| self.workspace.retained(entry.id).clone())
                .unwrap_or_else(|| InteractiveDocument::from_content(base.content.clone()));
            let mut file = existing
                .map(|entry| entry.snapshot(&self.workspace))
                .unwrap_or_else(|| base.clone());
            if document.text() != base.text()
                || file.fingerprint != base.fingerprint
                || file.encoding != base.encoding
            {
                if document.is_dirty() || base.is_dirty() {
                    return Err(format!(
                        "{} changed since the search. Refresh search before replacing it.",
                        change.path.display()
                    ));
                }
                // Refresh only the staged clone. All participants must pass
                // their byte-range and snapshot checks before publication.
                // A separate history entry makes batch Undo return to fresh
                // disk text while retaining older editor history.
                if let Some(edit) = external_refresh_edit(document.text(), base.text()) {
                    document.apply_byte_edits(
                        HistoryTag::Local(document.revision()), vec![edit],
                    ).map_err(|error| format!("{} cannot refresh content: {error}. Refresh search before replacing it.", change.path.display()))?;
                }
                document.mark_saved_text(base.content.snapshot());
                let native_path = file.path.clone();
                file = base.clone();
                file.path = native_path.or_else(|| Some(change.path.clone()));
            }
            if document.text() != change.before.as_ref() {
                return Err(format!(
                    "{} changed since the search. Run Find again.",
                    change.path.display()
                ));
            }
            document
                .apply_byte_edits(HistoryTag::FolderBatch(id), change.edits.clone())
                .map_err(|e| e.to_string())?;
            if document.text() != change.after.as_ref() {
                return Err("Replacement does not match its selected edits.".into());
            }
            prepared.push((key, &change.path, file, document));
        }
        let participants = prepared.iter().map(|(key, _, _, _)| key.clone()).collect();
        for (key, path, file, document) in prepared {
            self.aliases.insert(path.clone(), key.clone());
            if let Some(path) = &file.path {
                self.aliases.insert(path.clone(), key.clone());
            }
            self.aliases.insert(key.clone(), key.clone());
            if let Some(entry) = self.documents.get_mut(&key) {
                *self.workspace.retained_mut(entry.id) = document;
                *entry = RetainedFile::from_snapshot(entry.id, file);
            } else {
                let id = self.workspace.retain(document);
                self.documents
                    .insert(key, RetainedFile::from_snapshot(id, file));
            }
        }
        self.next_batch = id;
        self.batches.insert(id, participants);
        self.batch_undo.push(id);
        self.batch_redo.clear();
        self.clamp_carets();
        self.invalidate_diff();
        Ok(id)
    }
    fn history_tag(&self, key: &std::path::Path, redo: bool) -> Option<HistoryTag> {
        let doc = self.workspace.retained(self.documents.get(key)?.id);
        if redo {
            doc.next_redo_tag()
        } else {
            doc.next_undo_tag()
        }
    }
    pub(super) fn batch_available(&self, id: u64, redo: bool) -> bool {
        self.batches.get(&id).is_some_and(|paths| {
            paths
                .iter()
                .all(|path| self.history_tag(path, redo) == Some(HistoryTag::FolderBatch(id)))
        })
    }
    pub(super) fn move_batch(&mut self, id: u64, redo: bool) -> Result<(), String> {
        if !self.batch_available(id, redo) {
            return Err(
                "Undo newer edits in the batch files before moving this replacement transaction."
                    .into(),
            );
        }
        let before = self.history_diff_snapshot();
        for path in &self.batches[&id] {
            let document = self.workspace.retained_mut(self.documents[path].id);
            let moved = if redo {
                document.redo_expected(HistoryTag::FolderBatch(id))
            } else {
                document.undo_expected(HistoryTag::FolderBatch(id))
            };
            debug_assert!(moved);
        }
        if redo {
            self.batch_redo.retain(|current| *current != id);
            self.batch_undo.push(id);
        } else {
            self.batch_undo.retain(|current| *current != id);
            self.batch_redo.push(id);
        }
        self.clamp_carets();
        self.invalidate_history_diff(before);
        Ok(())
    }
    pub(in crate::app) fn can_undo_batch(&self) -> bool {
        self.batch_undo
            .last()
            .is_some_and(|id| self.batch_available(*id, false))
    }
    pub(in crate::app) fn can_redo_batch(&self) -> bool {
        self.batch_redo
            .last()
            .is_some_and(|id| self.batch_available(*id, true))
    }
    pub(in crate::app) fn undo_batch(&mut self, redo: bool) -> Result<(), String> {
        let id = if redo {
            self.batch_redo.last()
        } else {
            self.batch_undo.last()
        }
        .copied()
        .ok_or_else(|| "No replacement batch is available.".to_owned())?;
        self.move_batch(id, redo)
    }
    pub(super) fn move_history(&mut self, redo: bool) {
        let active_paths: Vec<PathBuf> = self
            .paths
            .as_ref()
            .map(|paths| paths.to_vec())
            .unwrap_or_else(|| self.side_sources.iter().flatten().cloned().collect());
        let preferred_path = self
            .paths
            .as_ref()
            .map(|paths| paths[self.selected_side].clone())
            .or_else(|| self.side_sources[self.selected_side].clone());
        let Some(preferred_path) = preferred_path else {
            return;
        };
        let preferred = self.key_for(&preferred_path);
        let own = self.history_tag(&preferred, redo);
        let fallback = self.workspace.active().and_then(|w| {
            if redo {
                w.next_redo_tag()
            } else {
                w.next_undo_tag()
            }
        });
        let Some(tag) = own.or(fallback) else {
            return;
        };
        if let HistoryTag::FolderBatch(id) = tag {
            if let Err(error) = self.move_batch(id, redo) {
                self.error = Some(error);
            }
        } else {
            let key = if own.is_some() {
                preferred
            } else {
                active_paths
                    .iter()
                    .map(|path| self.key_for(path))
                    .find(|key| self.history_tag(key, redo) == Some(tag))
                    .expect("active history tag belongs to an active document")
            };
            let before = self.history_diff_snapshot();
            let document = self.workspace.retained_mut(self.documents[&key].id);
            let moved = if redo {
                document.redo_expected(tag)
            } else {
                document.undo_expected(tag)
            };
            debug_assert!(moved);
            self.clamp_carets();
            self.invalidate_history_diff(before);
        }
    }
    /// Editor and transfer paths call this after every mutation so an older
    /// background result cannot paint alignment for new working-copy text.
    pub(in crate::app) fn invalidate_diff(&mut self) {
        self.pending_navigation_scroll = [false; 2];
        if !self.editing {
            if let (Some(cached), Some(diff)) = (&self.readonly_presentation, &self.diff) {
                let top = (self.scroll[0] / cached.row_height).floor() as usize;
                if let Some(row) = cached.rows.get(top).and_then(|index| diff.rows.get(*index)) {
                    self.readonly_pending_anchor = Some((
                        [
                            row.left.as_ref().map(|line| line.0),
                            row.right.as_ref().map(|line| line.0),
                        ],
                        self.scroll[0] % cached.row_height,
                    ));
                }
            }
        }
        self.readonly_presentation = None;
        if let Some(job) = self.diff_job.take() {
            job.cancel.store(true, Ordering::Relaxed);
            self.retired_diffs.push(job);
        }
        self.diff = None;
        self.presentation.clear();
        self.diff_rows.clear();
        if let Some(ctx) = &self.editor_context {
            ctx.memory_mut(|memory| {
                memory
                    .data
                    .remove::<usize>(egui::Id::new("interactive-diff-navigation"))
            });
        }
        self.diff_dirty = self.engine_enabled();
        self.diff_not_before = Some(Instant::now() + Duration::from_millis(150));
    }
    pub(super) fn merge_decoration(&self, side: usize) -> MergeDecoration {
        self.presentation
            .decoration(side, self.diff.as_ref(), self.merge_options[2])
    }
    pub(super) fn capture_merge_presentation(&self) -> Option<PendingMergePresentation> {
        (self.editing && self.run_diff && (self.diff.is_some() || self.presentation.has_pending()))
            .then(|| {
                self.presentation.capture(
                    self.diff.as_ref(),
                    self.merge_options[2],
                    self.footer_legend_counts(),
                    self.diff_rows.len(),
                )
            })
    }
    pub(super) fn history_diff_snapshot(&self) -> Option<[Arc<str>; 2]> {
        (self.editing && self.run_diff && (self.diff.is_some() || self.presentation.has_pending()))
            .then(|| {
                self.workspace.active().map(|workspace| {
                    std::array::from_fn(|side| {
                        workspace.document(side_of(side)).content().snapshot()
                    })
                })
            })
            .flatten()
    }
    pub(super) fn invalidate_history_diff(&mut self, before: Option<[Arc<str>; 2]>) {
        let mut presentation = before
            .as_ref()
            .and_then(|_| self.capture_merge_presentation());
        let mut cursors = [None; 2];
        self.invalidate_diff();
        if let (Some(before), Some(presentation), Some(workspace)) =
            (before, &mut presentation, self.workspace.active())
        {
            for side in 0..2 {
                let after = workspace.text(side_of(side));
                if let Some((range, replacement)) = external_refresh_edit(&before[side], after) {
                    cursors[side] = Some(range.start + replacement.len());
                    presentation.rebase(side, &before[side], range, after);
                }
            }
        }
        self.presentation.replace_pending(presentation);
        for (side, cursor) in cursors.into_iter().enumerate() {
            if let Some(cursor) = cursor {
                self.restore_editor_byte_cursor(side, cursor);
            }
        }
    }
    pub(super) fn invalidate_edited_diff(
        &mut self,
        side: usize,
        before: &str,
        range: Range<usize>,
    ) {
        let mut presentation = self.capture_merge_presentation();
        let selected = self.workspace.selected(side_of(side));
        let shared_file =
            selected.is_some() && selected == self.workspace.selected(side_of(1 - side));
        self.invalidate_diff();
        if let (Some(presentation), Some(workspace)) = (&mut presentation, self.workspace.active())
        {
            for target in 0..2 {
                let after = workspace.text(side_of(target));
                if target == side || shared_file {
                    presentation.rebase(target, before, range.clone(), after);
                }
            }
        }
        self.presentation.replace_pending(presentation);
    }
}
