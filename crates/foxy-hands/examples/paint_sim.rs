//! Offline check of Foxy Paint: composes scenes from the art library, plans painting them on a blank Paint-sized
//! canvas, and saves the target and the planner's predicted canvas as PNGs with the plan's numbers. Nothing on
//! screen is touched.
//!
//! cargo run -p foxy-hands --example paint_sim --release -- <folder> [W H]

use std::time::Instant;

use anyhow::Result;
use foxy_hands::art::Scene;
use foxy_hands::paint::{self, Image, PlanOptions, Target};

pub const SCENES: &[(&str, &str)] = &[
    ("house-sunny", "sky day; ground grass; house; tree; sun; 2 clouds"),
    ("cat-garden", "sky day; ground garden; cat; tulip; rose; sunflower; tree; sun"),
    ("red-car-sunset", "sky sunset; ground road; car red; sun"),
    ("mountain-lake", "sky day; ground lake; snow-capped mountain; mountain; 2 evergreen trees; cloud; sun"),
    ("birthday-cake", "birthday cake"),
    ("beach", "sky day; ground beach; 2 palm trees; sailboat; sun; cloud"),
    ("winter-night", "sky night; ground snow; house; snowman; 2 evergreen trees; crescent moon"),
    ("farm", "sky day; ground field; cow; pig; chicken; tractor; sun; cloud"),
    ("city", "sky dawn; ground road; office building; houses; bus; taxi; person walking"),
    ("space", "sky space; ground moon; rocket; astronaut; ringed planet; star"),
];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let out = std::path::PathBuf::from(args.get(1).cloned().unwrap_or_else(|| ".".into()));
    let w: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1152);
    let h: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(648);
    std::fs::create_dir_all(&out)?;
    let blank = Image::new(w, h, 0xffffff);
    for (name, src) in SCENES {
        let t = Instant::now();
        let scene = Scene::parse(src, None)?;
        let svg = scene.to_svg(w as f64, h as f64);
        let img = paint::render_target(&svg, w, h)?;
        let mut target = Target::quantize(&img, 24);
        let regions = paint::regions(&mut target, 12);
        let plan = paint::plan(&target, &regions, &blank, PlanOptions::default(), &[]);
        let ms = t.elapsed().as_millis();
        let sim = paint::similarity(&target, &plan.predicted);
        let vs_render = {
            let mut exact = Target::quantize(&img, 250);
            exact.palette.truncate(exact.palette.len());
            paint::similarity(&exact, &plan.predicted)
        };
        println!(
            "{name:16} colours {:2} regions {:4} painted {:4} strokes {:4} fills {:3} points {:6} est {:5.1} s plan {ms} ms | {} | vs render {:.2}",
            plan.colours(),
            plan.regions,
            plan.painted,
            plan.strokes(),
            plan.fills(),
            plan.steps.iter().map(|s| if let paint::Step::Stroke(p) = s { p.len() } else { 0 }).sum::<usize>(),
            plan.estimate_ms() as f64 / 1000.0,
            sim.describe(),
            vs_render.score()
        );
        if std::env::var("SIM_DEBUG").is_ok() {
            let mut hist = std::collections::BTreeMap::new();
            for s in &plan.steps {
                if let paint::Step::Stroke(p) = s {
                    let span = p.iter().map(|q| q.1).max().unwrap_or(0) - p.iter().map(|q| q.1).min().unwrap_or(0);
                    *hist.entry((p.len().min(6), span.min(5))).or_insert(0) += 1;
                }
            }
            println!("   strokes by (points, rows): {hist:?}");
        }
        std::fs::write(out.join(format!("{name}-target.png")), paint::png(&img)?)?;
        std::fs::write(out.join(format!("{name}-plan.png")), paint::png(&plan.predicted)?)?;
        std::fs::write(out.join(format!("{name}.svg")), svg)?;
    }
    Ok(())
}
