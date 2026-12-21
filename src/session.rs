//! Stateful live painting session with layers, undo/redo, timelapse revisions, and native `.rm` export.

use std::path::{Path, PathBuf};

use remarkable_ink::{CanvasProfile, InkLayer, Orientation, SceneBuilder};
use serde::{Deserialize, Serialize};

use crate::dsl::{BrushState, GridBounds, GridSpace, LayerDirective, LayeredStroke, compile_dsl};
use crate::error::{Error, Result};
use crate::journal::{Journal, JournalEntry, SessionMeta, now_ms};

/// Summary of one historical revision for timelapse scrubbing and status display.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RevisionSummary {
    pub rev: usize,
    pub ts_ms: u64,
    pub strokes_added: usize,
    pub total_strokes: usize,
    pub bounds: Option<GridBounds>,
    pub dsl: String,
}

/// Snapshot of a single layer's metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerSummary {
    pub name: String,
    pub visible: bool,
    pub strokes: usize,
    pub points: usize,
    pub estimated_bytes: usize,
}

/// Compact token-efficient status receipt returned after paint, undo, redo, or status calls.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionStatus {
    pub title: String,
    pub profile: CanvasProfile,
    pub orientation: Orientation,
    pub grid_width: f32,
    pub grid_height: f32,
    pub rev: usize,
    pub max_redo: usize,
    pub total_strokes: usize,
    pub total_points: usize,
    pub estimated_bytes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_bytes: Option<usize>,
    pub active_layer: String,
    pub layers: Vec<LayerSummary>,
    pub last_bounds: Option<GridBounds>,
}

/// Compact receipt returned by [`StudioSession::paint`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaintReceipt {
    pub rev: usize,
    pub strokes_added: usize,
    pub total_strokes: usize,
    pub total_points: usize,
    pub active_layer: String,
    pub bounds: Option<GridBounds>,
}

impl PaintReceipt {
    /// Formats a terse 1-line text receipt for token-efficient agent output.
    pub fn compact_line(&self) -> String {
        let b = match self.bounds {
            Some(b) => format!(
                " bounds={:.0},{:.0},{:.0},{:.0}",
                b.min_x, b.min_y, b.max_x, b.max_y
            ),
            None => String::new(),
        };
        format!(
            "ok rev={} +{} strokes (total {} / {} pts) layer={}{}",
            self.rev,
            self.strokes_added,
            self.total_strokes,
            self.total_points,
            self.active_layer,
            b
        )
    }
}

#[derive(Clone, Debug)]
struct RevisionSnapshot {
    rev: usize,
    ts_ms: u64,
    dsl: String,
    strokes_added: usize,
    bounds: Option<GridBounds>,
    layers: Vec<InkLayer>,
    brush: BrushState,
}

/// Live stateful painting session backed by an append-only JSONL journal.
#[derive(Clone, Debug)]
pub struct StudioSession {
    dir: PathBuf,
    journal: Journal,
    meta: SessionMeta,
    space: GridSpace,
    /// `history[0]` is the empty initial canvas (`rev = 0`); `history[rev]` is the exact state at `rev`.
    history: Vec<RevisionSnapshot>,
    /// Current revision index into `history` (`0..history.len()`).
    cursor: usize,
    /// Monotonic counter for deterministic synthesis seeds.
    seed_counter: u64,
}

impl StudioSession {
    /// Opens an existing session in `dir` or initializes a fresh one with `profile` and `orientation`.
    pub fn open_or_create(
        dir: impl AsRef<Path>,
        profile: CanvasProfile,
        orientation: Orientation,
        title: impl Into<String>,
    ) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        let journal = Journal::in_dir(&dir);
        if journal.exists() {
            return Self::open(dir);
        }
        let meta = SessionMeta {
            profile,
            orientation,
            title: title.into(),
            created_ms: now_ms(),
        };
        journal.append(&JournalEntry::Init { meta: meta.clone() })?;
        Ok(Self::from_meta(dir, journal, meta))
    }

    /// Opens an existing session from `dir/journal.jsonl`, replaying all batches, undos, and redos.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        let journal = Journal::in_dir(&dir);
        let entries = journal.read_all()?;
        let Some(JournalEntry::Init { meta }) = entries.first().cloned() else {
            return Err(Error::Journal(
                "journal missing initial session header".to_string(),
            ));
        };
        let mut session = Self::from_meta(dir, journal, meta);
        for entry in entries.into_iter().skip(1) {
            match entry {
                JournalEntry::Init { .. } => {}
                JournalEntry::Paint { dsl, ts_ms, .. } => {
                    session.apply_dsl_inner(&dsl, ts_ms, false)?;
                }
                JournalEntry::Undo { count, .. } => {
                    session.cursor = session.cursor.saturating_sub(count);
                }
                JournalEntry::Redo { count, .. } => {
                    let max_idx = session.history.len().saturating_sub(1);
                    session.cursor = (session.cursor + count).min(max_idx);
                }
            }
        }
        Ok(session)
    }

    fn from_meta(dir: PathBuf, journal: Journal, meta: SessionMeta) -> Self {
        let space = GridSpace::new(meta.profile, meta.orientation);
        let init_snap = RevisionSnapshot {
            rev: 0,
            ts_ms: meta.created_ms,
            dsl: String::new(),
            strokes_added: 0,
            bounds: None,
            layers: vec![InkLayer::new("main")],
            brush: BrushState::default(),
        };
        Self {
            dir,
            journal,
            meta,
            space,
            history: vec![init_snap],
            cursor: 0,
            seed_counter: 1,
        }
    }

    /// Returns the session directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns the coordinate grid mapper for this session.
    pub fn space(&self) -> GridSpace {
        self.space
    }

    /// Returns the session metadata.
    pub fn meta(&self) -> &SessionMeta {
        &self.meta
    }

    /// Returns the active revision number (`0` = blank canvas).
    pub fn rev(&self) -> usize {
        self.cursor
    }

    /// Returns total committed snapshots in the current timeline (including `rev 0`).
    pub fn timeline_len(&self) -> usize {
        self.history.len()
    }

    /// Returns the active sticky brush state.
    pub fn brush_state(&self) -> &BrushState {
        &self.history[self.cursor].brush
    }

    /// Executes a compact DSL script, updating the live canvas and appending to the journal.
    pub fn paint(&mut self, dsl: &str) -> Result<PaintReceipt> {
        self.apply_dsl_inner(dsl, now_ms(), true)
    }

    fn apply_dsl_inner(&mut self, dsl: &str, ts_ms: u64, persist: bool) -> Result<PaintReceipt> {
        let current = &self.history[self.cursor];
        let compiled = compile_dsl(dsl, self.space, &current.brush, self.seed_counter)?;

        // Handle inline undo/redo commands cleanly when present without strokes.
        if compiled.strokes.is_empty() && compiled.directives.is_empty() {
            if compiled.undo_steps > 0 {
                return self.undo_inner(compiled.undo_steps, ts_ms, persist);
            }
            if compiled.redo_steps > 0 {
                return self.redo_inner(compiled.redo_steps, ts_ms, persist);
            }
        }

        let mut layers = current.layers.clone();
        for dir in &compiled.directives {
            apply_layer_directive(&mut layers, dir);
        }
        let strokes_added = compiled.strokes.len();
        for LayeredStroke { layer, stroke } in compiled.strokes {
            ensure_layer(&mut layers, &layer).push_stroke(stroke);
        }

        // Truncate abandoned redo branch on new edits.
        self.history.truncate(self.cursor + 1);
        let next_rev = self.cursor + 1;
        let snapshot = RevisionSnapshot {
            rev: next_rev,
            ts_ms,
            dsl: dsl.trim().to_string(),
            strokes_added,
            bounds: compiled.bounds,
            layers,
            brush: compiled.final_state,
        };
        let total_strokes = count_strokes(&snapshot.layers);
        let total_points = count_points(&snapshot.layers);
        let active_layer = snapshot.brush.layer.clone();
        let bounds = snapshot.bounds;
        self.history.push(snapshot);
        self.cursor = next_rev;
        self.seed_counter = self.seed_counter.wrapping_add(1);

        if persist {
            self.journal.append(&JournalEntry::Paint {
                rev: next_rev,
                ts_ms,
                dsl: dsl.trim().to_string(),
                strokes_added,
                bounds,
            })?;
        }

        Ok(PaintReceipt {
            rev: next_rev,
            strokes_added,
            total_strokes,
            total_points,
            active_layer,
            bounds,
        })
    }

    /// Rolls back `count` revisions (clamped to `0`).
    pub fn undo(&mut self, count: usize) -> Result<PaintReceipt> {
        self.undo_inner(count.max(1), now_ms(), true)
    }

    fn undo_inner(&mut self, count: usize, ts_ms: u64, persist: bool) -> Result<PaintReceipt> {
        let actual = count.min(self.cursor);
        self.cursor -= actual;
        if persist && actual > 0 {
            self.journal.append(&JournalEntry::Undo {
                rev: self.cursor,
                ts_ms,
                count: actual,
            })?;
        }
        let snap = &self.history[self.cursor];
        Ok(PaintReceipt {
            rev: self.cursor,
            strokes_added: 0,
            total_strokes: count_strokes(&snap.layers),
            total_points: count_points(&snap.layers),
            active_layer: snap.brush.layer.clone(),
            bounds: snap.bounds,
        })
    }

    /// Re-applies `count` previously undone revisions.
    pub fn redo(&mut self, count: usize) -> Result<PaintReceipt> {
        self.redo_inner(count.max(1), now_ms(), true)
    }

    fn redo_inner(&mut self, count: usize, ts_ms: u64, persist: bool) -> Result<PaintReceipt> {
        let max_idx = self.history.len().saturating_sub(1);
        let avail = max_idx.saturating_sub(self.cursor);
        let actual = count.min(avail);
        self.cursor += actual;
        if persist && actual > 0 {
            self.journal.append(&JournalEntry::Redo {
                rev: self.cursor,
                ts_ms,
                count: actual,
            })?;
        }
        let snap = &self.history[self.cursor];
        Ok(PaintReceipt {
            rev: self.cursor,
            strokes_added: snap.strokes_added,
            total_strokes: count_strokes(&snap.layers),
            total_points: count_points(&snap.layers),
            active_layer: snap.brush.layer.clone(),
            bounds: snap.bounds,
        })
    }

    /// Builds valid native v6 `.rm` bytes for the current revision.
    pub fn to_rm_bytes(&self) -> Result<Vec<u8>> {
        self.to_rm_bytes_at(self.cursor)
    }

    /// Builds valid native v6 `.rm` bytes at any historical revision `0..=history.len()-1`.
    pub fn to_rm_bytes_at(&self, rev: usize) -> Result<Vec<u8>> {
        let snap = self.history.get(rev).ok_or_else(|| {
            Error::InvalidArgument(format!(
                "revision {rev} out of range (0..={})",
                self.history.len().saturating_sub(1)
            ))
        })?;
        let mut builder = SceneBuilder::new();
        for layer in &snap.layers {
            builder.add_layer(layer.clone());
        }
        Ok(builder.to_rm_bytes()?)
    }

    /// Returns the dirty bounding box of the active revision (if any).
    pub fn last_bounds(&self) -> Option<GridBounds> {
        self.history[self.cursor].bounds
    }

    /// Returns revision summaries `0..=cursor` for timelapse playback.
    pub fn history_summaries(&self) -> Vec<RevisionSummary> {
        self.history[..=self.cursor]
            .iter()
            .map(|snap| RevisionSummary {
                rev: snap.rev,
                ts_ms: snap.ts_ms,
                strokes_added: snap.strokes_added,
                total_strokes: count_strokes(&snap.layers),
                bounds: snap.bounds,
                dsl: snap.dsl.clone(),
            })
            .collect()
    }

    /// Returns a compact structured status summary of the live canvas.
    pub fn status(&self) -> SessionStatus {
        let snap = &self.history[self.cursor];
        let layers: Vec<LayerSummary> = snap
            .layers
            .iter()
            .map(|l| LayerSummary {
                name: l.name.clone(),
                visible: l.visible,
                strokes: l.strokes.len(),
                points: l.point_count(),
                estimated_bytes: remarkable_ink::estimate_layer_bytes(l),
            })
            .collect();
        let total_strokes = count_strokes(&snap.layers);
        let total_points = count_points(&snap.layers);
        let estimated_bytes = remarkable_ink::estimate_scene_bytes(&snap.layers);
        SessionStatus {
            title: self.meta.title.clone(),
            profile: self.meta.profile,
            orientation: self.meta.orientation,
            grid_width: crate::dsl::GRID_WIDTH,
            grid_height: self.space.grid_height,
            rev: self.cursor,
            max_redo: self.history.len().saturating_sub(1 + self.cursor),
            total_strokes,
            total_points,
            estimated_bytes,
            exact_bytes: None,
            active_layer: snap.brush.layer.clone(),
            layers,
            last_bounds: snap.bounds,
        }
    }

    /// Returns session status populated with the exact serialized v6 `.rm` byte size.
    pub fn status_exact(&self) -> Result<SessionStatus> {
        let mut st = self.status();
        st.exact_bytes = Some(self.to_rm_bytes()?.len());
        Ok(st)
    }
}

fn ensure_layer<'a>(layers: &'a mut Vec<InkLayer>, name: &str) -> &'a mut InkLayer {
    if let Some(pos) = layers.iter().position(|l| l.name == name) {
        return &mut layers[pos];
    }
    layers.push(InkLayer::new(name));
    layers.last_mut().expect("just pushed")
}

fn apply_layer_directive(layers: &mut Vec<InkLayer>, dir: &LayerDirective) {
    match dir {
        LayerDirective::Select(name) => {
            let _ = ensure_layer(layers, name);
        }
        LayerDirective::SetVisible { name, visible } => {
            ensure_layer(layers, name).visible = *visible;
        }
        LayerDirective::Clear(name) => {
            ensure_layer(layers, name).strokes.clear();
        }
        LayerDirective::MoveTop(name) => {
            if let Some(pos) = layers.iter().position(|l| l.name == *name) {
                let item = layers.remove(pos);
                layers.push(item);
            }
        }
        LayerDirective::MoveBottom(name) => {
            if let Some(pos) = layers.iter().position(|l| l.name == *name) {
                let item = layers.remove(pos);
                layers.insert(0, item);
            }
        }
    }
}

fn count_strokes(layers: &[InkLayer]) -> usize {
    layers.iter().map(|l| l.strokes.len()).sum()
}

fn count_points(layers: &[InkLayer]) -> usize {
    layers.iter().map(InkLayer::point_count).sum()
}
