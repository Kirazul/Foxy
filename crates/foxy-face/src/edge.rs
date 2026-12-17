//! Which screen edge Foxy uses, how big his lane is and where it sits. Pure geometry, ported from the
//! preview's `laneSize`, `laneRect`, `fit` and `chooseEdge`.

use foxy_core::{Pose, Rect};

use crate::assets::{self, Art, PoseFile};

/// A screen edge. Left uses the right-edge art mirrored; top uses the bottom-edge art turned 180°.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Edge {
    Right,
    Left,
    Bottom,
    Top,
}

impl Edge {
    pub const ALL: [Edge; 4] = [Edge::Right, Edge::Left, Edge::Bottom, Edge::Top];

    /// The art set drawn on this edge.
    pub fn art(self) -> Art {
        match self {
            Edge::Right | Edge::Left => Art::Right,
            Edge::Bottom | Edge::Top => Art::Bottom,
        }
    }

    /// True for the left and right edges, whose lanes move vertically.
    pub fn is_side(self) -> bool {
        matches!(self, Edge::Right | Edge::Left)
    }

    /// The pose file drawn for `pose` on this edge.
    pub fn file(self, pose: Pose) -> PoseFile {
        // Typing reads wrong upside down, so on the top edge he thinks instead.
        let pose = if self == Edge::Top && pose == Pose::Type { Pose::Think } else { pose };
        assets::pose_file(self.art(), pose)
    }

    /// Offset of the sprite inside its lane for a hidden fraction (1 = fully behind the edge).
    pub fn hidden_offset(self, amount: f64, lane_w: i32, lane_h: i32) -> (i32, i32) {
        let (dx, dy) = self.hidden_offset_f(amount, lane_w, lane_h);
        (dx.round() as i32, dy.round() as i32)
    }

    /// [`Edge::hidden_offset`] without rounding (the compositor places sprites at sub-pixel offsets).
    pub fn hidden_offset_f(self, amount: f64, lane_w: i32, lane_h: i32) -> (f64, f64) {
        let (w, h) = (lane_w as f64, lane_h as f64);
        match self {
            Edge::Right => (amount * w, 0.0),
            Edge::Left => (-amount * w, 0.0),
            Edge::Bottom => (0.0, amount * h),
            Edge::Top => (0.0, -amount * h),
        }
    }
}

/// Fox size: pose height relative to the work-area height.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FoxSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl FoxSize {
    pub fn share(self) -> f64 {
        match self {
            FoxSize::Small => 0.09,
            FoxSize::Medium => 0.12,
            FoxSize::Large => 0.17,
        }
    }

    /// "small" / "medium" / "large" (FOXY_FOX_SIZE); anything else is Medium.
    pub fn parse(s: &str) -> FoxSize {
        match s.trim().to_ascii_lowercase().as_str() {
            "small" | "s" => FoxSize::Small,
            "large" | "l" | "big" => FoxSize::Large,
            _ => FoxSize::Medium,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FoxSize::Small => "small",
            FoxSize::Medium => "medium",
            FoxSize::Large => "large",
        }
    }
}

static FOX_SIZE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);

/// Change the fox size; takes effect the next time Foxy enters the screen.
pub fn set_fox_size(size: FoxSize) {
    FOX_SIZE.store(size as u8, std::sync::atomic::Ordering::Relaxed);
}

pub fn fox_size() -> FoxSize {
    match FOX_SIZE.load(std::sync::atomic::Ordering::Relaxed) {
        0 => FoxSize::Small,
        1 => FoxSize::Medium,
        2 => FoxSize::Large,
        _ => std::env::var("FOXY_FOX_SIZE").map(|v| FoxSize::parse(&v)).unwrap_or_default(),
    }
}

/// Pixel scale from the pose art to the screen: the art sheet is ~560 px tall and that becomes the fox size's
/// share of the work-area height. One scale for every pose keeps them the same size relative to each other.
pub fn art_scale(work_area: &Rect) -> f64 {
    art_scale_for(work_area, fox_size())
}

pub fn art_scale_for(work_area: &Rect, size: FoxSize) -> f64 {
    work_area.h.max(1) as f64 * size.share() / assets::SHEET_HEIGHT as f64
}

/// Size of a pose on screen at `scale`.
pub fn pose_box(file: PoseFile, scale: f64) -> (i32, i32) {
    let (w, h) = assets::dims(file);
    (((w as f64) * scale).round().max(1.0) as i32, ((h as f64) * scale).round().max(1.0) as i32)
}

/// A lane is as big as the largest pose drawn on that edge, so changing pose never resizes the window.
pub fn lane_size(edge: Edge, scale: f64) -> (i32, i32) {
    const ALL_POSES: [Pose; 9] =
        [Pose::Peek, Pose::Curious, Pose::Think, Pose::Type, Pose::Ask, Pose::Happy, Pose::Puzzled, Pose::Shh, Pose::Bye];
    ALL_POSES.iter().map(|&p| pose_box(edge.file(p), scale)).fold((1, 1), |(w, h), (pw, ph)| (w.max(pw), h.max(ph)))
}

/// The lane rectangle glued to `edge` of the work area, centred on `along` (y for side edges, x otherwise)
/// and kept `margin` px away from the corners.
pub fn lane_rect(edge: Edge, along: i32, wa: &Rect, size: (i32, i32), margin: i32) -> Rect {
    let (w, h) = size;
    let clamp = |v: i32, lo: i32, hi: i32| if hi < lo { (lo + hi) / 2 } else { v.clamp(lo, hi) };
    match edge {
        Edge::Right => Rect::new(wa.x + wa.w - w, clamp(along - h / 2, wa.y + margin, wa.y + wa.h - h - margin), w, h),
        Edge::Left => Rect::new(wa.x, clamp(along - h / 2, wa.y + margin, wa.y + wa.h - h - margin), w, h),
        Edge::Bottom => Rect::new(clamp(along - w / 2, wa.x + margin, wa.x + wa.w - w - margin), wa.y + wa.h - h, w, h),
        Edge::Top => Rect::new(clamp(along - w / 2, wa.x + margin, wa.x + wa.w - w - margin), wa.y, w, h),
    }
}

/// Where a pose of `pose` size sits inside a lane of `lane` size: flush with the edge it was cut on.
pub fn fit(edge: Edge, lane: (i32, i32), pose: (i32, i32)) -> (i32, i32) {
    let ((lw, lh), (pw, ph)) = (lane, pose);
    match edge {
        Edge::Right => (lw - pw, lh - ph),
        Edge::Left => (0, lh - ph),
        Edge::Bottom => ((lw - pw) / 2, lh - ph),
        Edge::Top => ((lw - pw + 1) / 2, 0),
    }
}

/// The along-edge coordinate for a target centre.
pub fn along_for(edge: Edge, target: &Rect) -> i32 {
    let (cx, cy) = target.center();
    if edge.is_side() { cy } else { cx }
}

/// Tuning for [`choose_edge`], in physical pixels (scale the preview values by DPI).
#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    /// Padding around the target that a lane must not cover.
    pub pad: i32,
    /// Bonus for staying on the current edge.
    pub stay: f64,
    /// Penalty for the top edge (hanging upside down is the last resort).
    pub top: f64,
    /// Corner margin for lanes.
    pub margin: i32,
}

impl Tuning {
    pub fn for_dpi(dpi: u32) -> Tuning {
        let s = dpi.max(96) as f64 / 96.0;
        Tuning { pad: (28.0 * s).round() as i32, stay: 160.0 * s, top: 60.0 * s, margin: (8.0 * s).round() as i32 }
    }
}

/// Pick the best edge near `target`: the closest lane that does not cover the target (inflated by
/// `pad`), preferring the current edge and avoiding the top. Returns the edge and the along coordinate.
pub fn choose_edge(
    target: &Rect,
    wa: &Rect,
    sizes: impl Fn(Edge) -> (i32, i32),
    current: Option<Edge>,
    t: Tuning,
) -> (Edge, i32) {
    let (cx, cy) = target.center();
    let keep_out = target.inflate(t.pad);
    let mut best: Option<(f64, Edge, i32)> = None;
    for edge in Edge::ALL {
        let along = along_for(edge, target);
        let r = lane_rect(edge, along, wa, sizes(edge), t.margin);
        let covers = r.intersects(&keep_out);
        let (lx, ly) = r.center();
        let dist = (((lx - cx) as f64).powi(2) + ((ly - cy) as f64).powi(2)).sqrt();
        let score = dist + if covers { 1e6 } else { 0.0 } - if Some(edge) == current { t.stay } else { 0.0 }
            + if edge == Edge::Top { t.top } else { 0.0 };
        if best.is_none_or(|(s, _, _)| score < s) {
            best = Some((score, edge, along));
        }
    }
    let (_, edge, along) = best.unwrap_or((0.0, Edge::Right, cy));
    (edge, along)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WA: Rect = Rect { x: 0, y: 0, w: 1920, h: 1032 };
    const LANE: (i32, i32) = (260, 300);
    const T: Tuning = Tuning { pad: 28, stay: 160.0, top: 60.0, margin: 8 };

    fn pick(target: Rect, current: Option<Edge>) -> Edge {
        choose_edge(&target, &WA, |_| LANE, current, T).0
    }

    #[test]
    fn picks_the_nearest_free_edge() {
        assert_eq!(pick(Rect::new(1500, 400, 100, 40), None), Edge::Right);
        assert_eq!(pick(Rect::new(300, 400, 100, 40), None), Edge::Left);
        assert_eq!(pick(Rect::new(900, 600, 100, 40), None), Edge::Bottom);
        assert_eq!(pick(Rect::new(900, 380, 100, 40), None), Edge::Top);
    }

    #[test]
    fn never_covers_the_target_when_it_can_avoid_it() {
        // Target hugging the right edge: the right lane would cover it.
        let t = Rect::new(1800, 400, 120, 60);
        let (e, along) = choose_edge(&t, &WA, |_| LANE, None, T);
        let r = lane_rect(e, along, &WA, LANE, T.margin);
        assert!(!r.intersects(&t.inflate(T.pad)), "{e:?} covers the target");
    }

    #[test]
    fn prefers_staying_put() {
        // Slightly closer to the bottom, but he is already on the right.
        let t = Rect::new(1450, 700, 80, 40);
        assert_eq!(pick(t, Some(Edge::Right)), Edge::Right);
    }

    #[test]
    fn lane_is_clamped_inside_the_work_area() {
        let r = lane_rect(Edge::Right, 5, &WA, LANE, 8);
        assert_eq!((r.x, r.y), (1920 - 260, 8));
        let r = lane_rect(Edge::Bottom, 5000, &WA, LANE, 8);
        assert_eq!((r.x + r.w, r.y + r.h), (1920 - 8, 1032));
        let wa2 = Rect::new(-1920, 100, 1920, 1000);
        let r = lane_rect(Edge::Left, 600, &wa2, LANE, 8);
        assert_eq!(r.x, -1920);
    }

    #[test]
    fn sprites_sit_flush_with_their_edge() {
        assert_eq!(fit(Edge::Right, (300, 400), (200, 380)), (100, 20));
        assert_eq!(fit(Edge::Left, (300, 400), (200, 380)), (0, 20));
        assert_eq!(fit(Edge::Bottom, (300, 400), (200, 380)), (50, 20));
        assert_eq!(fit(Edge::Top, (300, 400), (200, 380)).1, 0);
    }

    #[test]
    fn hidden_offsets_point_out_of_the_screen() {
        assert_eq!(Edge::Right.hidden_offset(1.0, 100, 50), (100, 0));
        assert_eq!(Edge::Left.hidden_offset(1.0, 100, 50), (-100, 0));
        assert_eq!(Edge::Bottom.hidden_offset(0.5, 100, 50), (0, 25));
        assert_eq!(Edge::Top.hidden_offset(1.0, 100, 50), (0, -50));
    }

    #[test]
    fn top_edge_thinks_instead_of_typing() {
        assert_eq!(Edge::Top.file(Pose::Type), Edge::Top.file(Pose::Think));
        assert_ne!(Edge::Bottom.file(Pose::Type), Edge::Bottom.file(Pose::Think));
        assert_eq!(Edge::Right.file(Pose::Curious), Edge::Right.file(Pose::Peek));
    }

    #[test]
    fn lane_scale_follows_the_fox_size() {
        for size in [FoxSize::Small, FoxSize::Medium, FoxSize::Large] {
            let s = art_scale_for(&WA, size);
            let (_, h) = lane_size(Edge::Right, s);
            let share = h as f64 / WA.h as f64;
            assert!((share - size.share()).abs() < 0.01, "{size:?} {share}");
        }
        assert_eq!(FoxSize::parse("Large"), FoxSize::Large);
        assert_eq!(FoxSize::parse("?"), FoxSize::Medium);
    }
}
