//! Retained documents, pair activation, and side-load lifecycle.

use super::*;

impl RetainedFile {
    pub(super) fn from_snapshot(id: versus::DocumentId, file: WorkingFile) -> Self {
        Self {
            id,
            path: file.path,
            identity: file.identity,
            encoding: file.encoding,
            fingerprint: file.fingerprint,
        }
    }
    pub(super) fn snapshot(&self, workspace: &TwoWayWorkspace) -> WorkingFile {
        WorkingFile {
            content: workspace.retained(self.id).content().clone(),
            path: self.path.clone(),
            identity: self.identity.clone(),
            encoding: self.encoding,
            fingerprint: self.fingerprint.clone(),
        }
    }
}

impl InteractiveView {
    /// Opening files is independent from comparisons. Missing paths create empty,
    /// saveable working copies so one-sided directory entries remain mergeable.
    pub(in crate::app) fn open_pair(&mut self, paths: [PathBuf; 2]) {
        if self.paths.as_ref() == Some(&paths) && self.loading.is_none() {
            return;
        }
        self.cache_active();
        self.readonly_pending_anchor = None;
        self.invalidate_diff();
        self.side_sources = [Some(paths[0].clone()), Some(paths[1].clone())];
        self.loading = None;
        if paths.iter().all(|path| {
            self.aliases.contains_key(path) && self.documents.contains_key(&self.key_for(path))
        }) {
            self.activate_pair(paths);
            self.status = "Restored retained working copies.".into();
            return;
        }
        let retained = self.export_working_files();
        let requested = paths.clone();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let retained_by_identity: BTreeMap<_, _> = retained
                .values()
                .map(|file| (file.identity_key(), file.clone()))
                .collect();
            let load = |path: &PathBuf| -> Result<WorkingFile, CompareError> {
                if let Some(file) = retained.get(path) {
                    return Ok(file.clone());
                }
                let identity = versus::resolve_working_file_identity(path)?;
                if let Some(file) = retained_by_identity.get(&identity) {
                    Ok(file.clone())
                } else {
                    load_working_file(Some(path))
                }
            };
            let result = match [load(&requested[0]), load(&requested[1])] {
                [Ok(left), Ok(right)] => Ok([left, right]),
                [Err(error), _] | [_, Err(error)] => Err(error.to_string()),
            };
            let _ = sender.send(result);
        });
        self.loading = Some((receiver, paths));
        self.status = "Loading selected working copies…".into();
        self.error = None;
    }
    /// Opens either editor independently. An absent side is deliberately not
    /// represented by a synthetic path or working file.
    pub(in crate::app) fn open_sources(&mut self, sources: [Option<PathBuf>; 2]) {
        for (side, source) in sources.into_iter().enumerate() {
            self.open_side(side, source);
        }
    }
    pub(in crate::app) fn open_side(&mut self, side: usize, path: Option<PathBuf>) {
        debug_assert!(side < 2);
        if self.side_sources[side] == path {
            return;
        }
        self.readonly_pending_anchor = None;
        self.invalidate_diff();
        self.paths = None;
        self.loading = None;
        self.side_loading[side] = None;
        self.side_sources[side] = path.clone();
        self.side_generation[side] = self.side_generation[side].wrapping_add(1);
        self.scroll[side] = 0.0;
        self.pending_navigation_scroll[side] = false;
        self.caret[side] = 0;
        self.expanded[side].clear();
        self.activate_side_workspace();
        let Some(path) = path else {
            self.loaded_sources = Some(self.side_sources.clone());
            return;
        };
        if self.aliases.contains_key(&path) && self.documents.contains_key(&self.key_for(&path)) {
            self.loaded_sources = Some(self.side_sources.clone());
            return;
        }
        let retained = self.export_working_files();
        let requested = path.clone();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let retained_by_identity: BTreeMap<_, _> = retained
                .values()
                .map(|file| (file.identity_key(), file.clone()))
                .collect();
            let result = if let Some(file) = retained.get(&requested) {
                Ok(file.clone())
            } else {
                versus::resolve_working_file_identity(&requested).and_then(|identity| {
                    retained_by_identity
                        .get(&identity)
                        .cloned()
                        .map(Ok)
                        .unwrap_or_else(|| load_working_file(Some(&requested)))
                })
            };
            let _ = sender.send(result.map_err(|error| error.to_string()));
        });
        self.side_loading[side] = Some(SideLoad { receiver, path });
        self.status = "Loading selected file…".into();
        self.error = None;
    }
    pub(in crate::app) fn set_editing(&mut self, editing: bool, diff_preferences: [bool; 3]) {
        let changed =
            self.editing != editing || (!editing && self.diff_options != diff_preferences);
        self.editing = editing;
        if editing {
            self.readonly_pending_anchor = None;
        }
        self.diff_options = diff_preferences;
        if changed {
            self.invalidate_diff();
        }
    }
    pub(in crate::app) fn set_run_diff(&mut self, enabled: bool) {
        if self.run_diff != enabled {
            if enabled && self.editing && !self.merge_options_initialized {
                self.merge_options = [true; 3];
                self.merge_options_initialized = true;
            }
            self.run_diff = enabled;
            self.invalidate_diff();
        }
    }
    /// A refresh only recomputes the current retained working copies.  It must
    /// never reload the paths, because a Merge workspace may contain edits that
    /// have not been saved yet.
    pub(in crate::app) fn refresh_diff(&mut self) {
        self.invalidate_diff();
        self.diff_not_before = None;
    }
    pub(in crate::app) fn can_refresh_diff(&self) -> bool {
        self.has_actual_pair()
            && self.loading.is_none()
            && self.side_loading.iter().all(Option::is_none)
            && self.diff_job.is_none()
    }
    pub(super) fn engine_enabled(&self) -> bool {
        !self.editing || self.run_diff
    }
    pub(in crate::app) fn is_saving(&self) -> bool {
        self.save_job.is_some() || self.external_save_busy
    }
    pub(in crate::app) fn set_external_save_busy(&mut self, busy: bool) {
        self.external_save_busy = busy;
    }
    pub(in crate::app) fn poll(&mut self, ctx: &egui::Context) {
        self.editor_context = Some(ctx.clone());
        let loaded = self
            .loading
            .as_ref()
            .and_then(|(receiver, _)| match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err("Working-copy loader stopped".into())),
                Err(TryRecvError::Empty) => None,
            });
        if let Some(result) = loaded {
            let (_, paths) = self.loading.take().unwrap();
            match result {
                Ok([left, right]) => {
                    for (side, file) in [left, right].into_iter().enumerate() {
                        self.register_file(paths[side].clone(), file);
                    }
                    self.activate_pair(paths);
                    self.status.clear();
                }
                Err(error) => self.error = Some(error),
            }
        }
        for side in 0..2 {
            let result =
                self.side_loading[side]
                    .as_ref()
                    .and_then(|load| match load.receiver.try_recv() {
                        Ok(result) => Some(result),
                        Err(TryRecvError::Disconnected) => Some(Err("File loader stopped".into())),
                        Err(TryRecvError::Empty) => None,
                    });
            let Some(result) = result else { continue };
            let load = self.side_loading[side].take().unwrap();
            if self.side_sources[side].as_ref() != Some(&load.path) {
                continue;
            }
            match result {
                Ok(file) => {
                    self.register_file(load.path, file);
                    self.activate_side_workspace();
                    self.loaded_sources = Some(self.side_sources.clone());
                    self.error = None;
                    self.status.clear();
                }
                Err(error) => self.error = Some(error),
            }
        }
        if self.loading.is_some() || self.side_loading.iter().any(Option::is_some) {
            ctx.request_repaint_after(std::time::Duration::from_millis(25));
        }
        self.poll_diff(ctx);
        self.poll_save(ctx);
    }
    pub(in crate::app) fn any_dirty(&self) -> bool {
        self.documents
            .values()
            .any(|entry| self.workspace.retained(entry.id).is_dirty())
    }
    pub(in crate::app) fn take_back_requested(&mut self) -> bool {
        std::mem::take(&mut self.back)
    }
    pub(in crate::app) fn run_diff_enabled(&self) -> bool {
        self.run_diff
    }
    pub(in crate::app) fn merge_options(&self) -> [bool; 3] {
        self.merge_options
    }
    pub(in crate::app) fn set_from_folders(&mut self, from_folders: bool) {
        self.from_folders = from_folders;
    }
    pub(in crate::app) fn take_loaded_paths(&mut self) -> Option<[PathBuf; 2]> {
        self.loaded_paths.take()
    }
    pub(in crate::app) fn take_loaded_sources(&mut self) -> Option<[Option<PathBuf>; 2]> {
        self.loaded_sources.take()
    }
    pub(in crate::app) fn current_sources(&self) -> [Option<PathBuf>; 2] {
        self.side_sources.clone()
    }
    pub(in crate::app) fn pair_paths(&self) -> Option<&[PathBuf; 2]> {
        self.loading
            .as_ref()
            .map(|(_, paths)| paths)
            .or(self.paths.as_ref())
    }
    pub(in crate::app) fn selected_source(&self, side: usize) -> Option<&PathBuf> {
        self.side_sources[side].as_ref()
    }
    pub(in crate::app) fn take_new_requested(&mut self) -> bool {
        std::mem::take(&mut self.new_requested)
    }
    pub(in crate::app) fn take_search_requested(&mut self) -> bool {
        std::mem::take(&mut self.search_requested)
    }
    pub(in crate::app) fn is_side_dirty(&self, side: usize) -> bool {
        self.workspace
            .active()
            .is_some_and(|workspace| workspace.is_dirty(side_of(side)))
    }
    pub(in crate::app) fn can_save_side(&self, side: usize) -> bool {
        self.editing
            && !self.is_saving()
            && self.side_has_file(side)
            && (self.is_side_dirty(side)
                || self.active_file(side).is_some_and(|file| {
                    matches!(file.fingerprint, versus::FileFingerprint::Missing)
                }))
    }
    /// Folder-wide replacement can make retained documents dirty while they
    /// are not open in either editor. The app routes this explicit Save Both
    /// request through its search owner so every retained copy is saved.
    pub(in crate::app) fn has_retained_dirty_documents(&self) -> bool {
        self.documents.iter().any(|(identity, retained)| {
            self.workspace.retained(retained.id).is_dirty()
                && !self
                    .side_sources
                    .iter()
                    .flatten()
                    .chain(self.paths.iter().flat_map(|paths| paths.iter()))
                    .any(|source| self.key_for(source) == *identity)
        })
    }
    pub(in crate::app) fn take_save_all_requested(&mut self) -> bool {
        std::mem::take(&mut self.save_all_requested)
    }
    pub(in crate::app) fn request_side_save(&mut self, side: usize) {
        if self.can_save_side(side) {
            self.request_save(vec![side]);
        }
    }
    pub(in crate::app) fn clear_error(&mut self) {
        if self.error.take().is_some() {
            self.status.clear();
        }
    }
    pub(in crate::app) fn error_details(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub(super) fn key_for(&self, path: &std::path::Path) -> PathBuf {
        self.aliases
            .get(path)
            .cloned()
            .unwrap_or_else(|| file_key(path))
    }
    pub(super) fn register_file(&mut self, path: PathBuf, file: WorkingFile) {
        let key = file.identity_key();
        // Loaders use retained snapshots. When one finishes across a first
        // save, its native document may already have a newer identity.
        if let Some(native) = &file.path
            && let Some(current) = self.aliases.get(native)
            && let Some(entry) = self.documents.get(current)
            && entry.path.as_ref() == Some(native)
            && (file.fingerprint == versus::FileFingerprint::Missing
                || entry.fingerprint == versus::FileFingerprint::Missing)
        {
            self.aliases.insert(path, current.clone());
            return;
        }
        self.register_aliases(path, &key, &file);
        self.documents.entry(key).or_insert_with(|| {
            let document = InteractiveDocument::from_content(file.content.clone());
            RetainedFile::from_snapshot(self.workspace.retain(document), file)
        });
    }
    pub(super) fn register_aliases(
        &mut self,
        path: PathBuf,
        key: &std::path::Path,
        file: &WorkingFile,
    ) {
        self.aliases.insert(path, key.to_path_buf());
        if let Some(original) = &file.path {
            self.aliases.insert(original.clone(), key.to_path_buf());
        }
        // A provisional key can be a different file's native spelling in a
        // case-sensitive Windows directory. Only cache actual paths until save.
        if file.fingerprint != versus::FileFingerprint::Missing {
            self.aliases
                .entry(key.to_path_buf())
                .or_insert_with(|| key.to_path_buf());
        }
    }
    pub(in crate::app) fn export_working_files(&self) -> BTreeMap<PathBuf, WorkingFile> {
        self.aliases
            .iter()
            .map(|(path, key)| (path.clone(), self.documents[key].snapshot(&self.workspace)))
            .collect()
    }
    pub(in crate::app) fn folder_revision_signature(&self) -> u64 {
        self.documents
            .values()
            .map(|entry| self.workspace.retained(entry.id).revision())
            .max()
            .unwrap_or(0)
    }
    pub(in crate::app) fn folder_document_revisions(&self) -> BTreeMap<PathBuf, u64> {
        self.documents
            .iter()
            .map(|(key, entry)| (key.clone(), self.workspace.retained(entry.id).revision()))
            .collect()
    }
    pub(in crate::app) fn loaded_pair_comparison(
        &self,
    ) -> Option<([PathBuf; 2], DirectoryEntryState)> {
        (self.engine_enabled() && self.diff.is_some()).then(|| {
            (
                self.paths.clone().unwrap(),
                if self.diff_rows.is_empty()
                    && self
                        .diff
                        .as_ref()
                        .is_some_and(|diff| diff.message.is_none())
                {
                    DirectoryEntryState::Same
                } else {
                    DirectoryEntryState::Different
                },
            )
        })
    }
    pub(super) fn activate_pair(&mut self, paths: [PathBuf; 2]) {
        self.side_sources = paths.clone().map(Some);
        self.activate_side_workspace();
        if let Some(presentation) = self.cache.get(&paths) {
            self.scroll = presentation.scroll;
            self.caret = presentation.caret;
            self.expanded = presentation.expanded.clone();
        } else {
            self.scroll = [0.0; 2];
            self.caret = [0; 2];
            self.expanded = [Vec::new(), Vec::new()];
        }
        self.generation = self.generation.wrapping_add(1);
        for side in 0..2 {
            self.side_generation[side] = self.side_generation[side].wrapping_add(1);
        }
        self.pending_navigation_scroll = [false; 2];
        self.loaded_paths = Some(paths);
        self.invalidate_diff();
        self.sync_editor_cursor(0);
        self.sync_editor_cursor(1);
    }
    pub(super) fn activate_side_workspace(&mut self) {
        let sides = self.side_sources.each_ref().map(|path| {
            path.as_ref().and_then(|path| {
                self.aliases
                    .get(path)
                    .and_then(|key| self.documents.get(key))
                    .map(|entry| entry.id)
            })
        });
        self.workspace.select(sides);
        self.paths = if sides.iter().all(Option::is_some) {
            Some(self.side_sources.clone().map(Option::unwrap))
        } else {
            None
        };
        self.clamp_carets();
    }
    pub(super) fn clamp_carets(&mut self) {
        for side in 0..2 {
            self.caret[side] = self.caret[side].min(self.workspace.line_count(side_of(side)));
        }
    }
    /// A completed save advances the baseline, while later edits remain in memory.
    pub(in crate::app) fn update_saved_files(
        &mut self,
        files: &BTreeMap<PathBuf, WorkingFile>,
    ) -> Vec<String> {
        let mut conflicts = Vec::new();
        for (path, saved) in files {
            let key = saved.identity_key();
            let previous = saved
                .path
                .as_ref()
                .and_then(|native| self.aliases.get(native))
                .filter(|alias| {
                    let entry = &self.documents[*alias];
                    entry.path == saved.path
                        && entry.fingerprint == versus::FileFingerprint::Missing
                })
                .cloned()
                .unwrap_or_else(|| key.clone());
            let Some(id) = self.documents.get(&previous).map(|entry| entry.id) else {
                self.register_file(path.clone(), saved.clone());
                continue;
            };
            self.workspace
                .retained_mut(id)
                .mark_saved_text(saved.content.snapshot());
            if previous == key {
                self.documents
                    .insert(key, RetainedFile::from_snapshot(id, saved.clone()));
                continue;
            }
            if let Some(other) = self.documents.get(&key) {
                let doc = self.workspace.retained(other.id);
                if doc.is_dirty() || doc.next_undo_tag().is_some() || doc.next_redo_tag().is_some()
                {
                    // Keep both independent edit histories accessible. The old
                    // identity makes another save fail closed on revalidation.
                    self.documents.get_mut(&previous).unwrap().fingerprint =
                        saved.fingerprint.clone();
                    conflicts.push(format!("{} was saved, but another working copy has its own edit history. Copy any pending edits before reopening the workspace.", path.display()));
                    continue;
                }
                // Release the redundant snapshot without shifting stable document IDs.
                *self.workspace.retained_mut(other.id) = InteractiveDocument::new("");
            }
            self.documents.remove(&previous);
            for retained_key in self
                .aliases
                .values_mut()
                .chain(self.batches.values_mut().flatten())
            {
                if *retained_key == previous {
                    *retained_key = key.clone();
                }
            }
            self.aliases.insert(key.clone(), key.clone());
            self.documents
                .insert(key, RetainedFile::from_snapshot(id, saved.clone()));
            self.activate_side_workspace();
            self.invalidate_diff();
        }
        conflicts
    }
}

pub(super) fn external_refresh_edit(before: &str, after: &str) -> Option<(Range<usize>, String)> {
    if before == after {
        return None;
    }
    let mut start = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !before.is_char_boundary(start) || !after.is_char_boundary(start) {
        start -= 1;
    }
    let mut suffix = before[start..]
        .bytes()
        .rev()
        .zip(after[start..].bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !before.is_char_boundary(before.len() - suffix)
        || !after.is_char_boundary(after.len() - suffix)
    {
        suffix -= 1;
    }
    Some((
        start..before.len() - suffix,
        after[start..after.len() - suffix].into(),
    ))
}

pub(super) fn file_key(path: &std::path::Path) -> PathBuf {
    versus::working_file_key(path)
}
