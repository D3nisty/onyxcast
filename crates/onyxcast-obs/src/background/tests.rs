//! Tests of the parts that need no GPU; `tests/background.rs` has the
//! filter in libobs.

use super::mask::{Fitting, Pace, Segmenter, View, edge, half, smooth};
use super::net::Net;
use super::*;

#[path = "../../tests/figure/mod.rs"]
mod figure;

fn from_half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from(bits >> 10 & 0x1f);
    if exponent == 0 {
        return 0.0;
    }
    sign * (1.0 + f32::from(bits & 0x3ff) / 1024.0) * 2f32.powi(exponent - 15)
}

/// The mask at each of the small picture's own pixels, as the shader works
/// it out.
fn values(fit: &[[u16; 4]], rgba: &[u8]) -> Vec<f32> {
    (fit.iter().zip(rgba.as_chunks::<4>().0))
        .map(|(fit, colour)| {
            let [r, g, b, rest] = fit.map(from_half);
            let [red, green, blue, _] = colour.map(|c| f32::from(c) / 255.0);
            r * red + g * green + b * blue + rest
        })
        .collect()
}

/// How much of `person` and `mask` (over a half) is in both, of what is in
/// either.
fn overlap(mask: &[f32], person: &[bool]) -> f32 {
    let pairs = || mask.iter().map(|m| *m > 0.5).zip(person);
    let both = pairs().filter(|(m, p)| *m && **p).count();
    let either = pairs().filter(|(m, p)| *m || **p).count();
    both as f32 / either.max(1) as f32
}

#[test]
fn both_models_find_a_drawn_person() {
    for view in [View::Wide, View::Square] {
        let (width, height) = view.size();
        // The square model looks at a squashed 4:3 picture.
        let (rgba, person) = match view {
            View::Wide => figure::figure(256, 144, 0.0),
            View::Square => {
                let (rgba, person) = figure::figure(320, 256, 0.0);
                let at = |i: usize| i / 256 * 320 + i % 256 * 320 / 256;
                (
                    (0..256 * 256)
                        .flat_map(|i| rgba[at(i) * 4..][..4].to_vec())
                        .collect(),
                    (0..256 * 256).map(|i| person[at(i)]).collect(),
                )
            }
        };
        let mut segmenter = Segmenter::new(view).unwrap();
        let fit = segmenter.segment(&rgba, 0, 0.0);
        assert_eq!(fit.len(), (width * height) as usize);
        let mask = values(fit, &rgba);
        let overlap = overlap(&mask, &person);
        assert!(overlap > 0.9, "{view:?}: {overlap}");
    }
}

#[test]
fn an_empty_room_has_nobody() {
    let (_, person) = figure::figure(256, 144, 0.0);
    // The person far outside the picture.
    let (room, nobody) = figure::figure(256, 144, 3.0);
    assert!(person.contains(&true) && !nobody.contains(&true));
    let mut segmenter = Segmenter::new(View::Wide).unwrap();
    let mask = values(segmenter.segment(&room, 0, 0.0), &room);
    let there = mask.iter().filter(|m| **m > 0.5).count();
    assert!(there < 256 * 144 / 100, "{there} pixels");
}

/// Both ways through the network give the same mask.
#[test]
fn the_slow_path_agrees_with_the_fast_one() {
    let (rgba, _) = figure::figure(256, 144, 0.1);
    let file = include_bytes!("../../models/selfie_segmenter_landscape.tflite");
    let mut net = Net::load(file).unwrap();
    let mut masks = Vec::new();
    for fast in [net.fast, false] {
        net.fast = fast;
        for (to, from) in net.input().iter_mut().zip(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .flat_map(|[r, g, b, _]| [*r, *g, *b]),
        ) {
            *to = f32::from(from) / 255.0;
        }
        masks.push(net.run().to_vec());
    }
    let worst = (masks[0].iter().zip(&masks[1])).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
    assert!(worst < 1e-3, "{worst}");
}

#[test]
fn a_broken_model_is_refused() {
    let file = include_bytes!("../../models/selfie_segmenter_landscape.tflite");
    assert!(Net::load(&[]).is_err());
    assert!(Net::load(b"\x1c\0\0\0TFL3").is_err());
    for len in [100, 5_000, 200_000] {
        assert!(Net::load(&file[..len]).is_err());
    }
}

#[test]
fn wide_pictures_take_the_wide_model() {
    assert_eq!(View::of(1920, 1080), View::Wide);
    assert_eq!(View::of(1280, 800), View::Wide);
    assert_eq!(View::of(640, 480), View::Square);
    assert_eq!(View::of(1080, 1920), View::Square);
}

#[test]
fn smoothing_calms_flicker_but_follows_movement() {
    // Off: the new mask as it is.
    let mut mask = vec![0.2];
    smooth(&mut mask, &[0.9], 1.0 / 30.0, 0.0);
    assert_eq!(mask, [0.9]);
    // A small change is followed slowly, a large one almost at once.
    let mut mask = vec![0.8, 0.0];
    smooth(&mut mask, &[0.9, 1.0], 1.0 / 30.0, 0.5);
    assert!(mask[0] > 0.81 && mask[0] < 0.85, "{mask:?}");
    assert!(mask[1] > 0.8, "{mask:?}");
    // Two short steps come as far as one of their length.
    let (mut one, mut two) = (vec![0.80], vec![0.80]);
    smooth(&mut one, &[0.85], 0.06, 0.5);
    smooth(&mut two, &[0.85], 0.03, 0.5);
    smooth(&mut two, &[0.85], 0.03, 0.5);
    assert!((one[0] - two[0]).abs() < 1e-4, "{one:?} {two:?}");
    // It gets there in the end.
    for _ in 0..100 {
        smooth(&mut one, &[0.3], 0.03, 1.0);
    }
    assert!((one[0] - 0.3).abs() < 0.01, "{one:?}");
}

/// A mask whose edge is a few pixels off moves to the picture's edge.
#[test]
fn the_mask_is_fitted_to_the_picture() {
    let (width, height) = (64, 32);
    let mut rgb = Vec::new();
    let mut rgba = Vec::new();
    let mut mask = Vec::new();
    for i in 0..width * height {
        let x = i % width;
        // The picture changes at 32; the mask runs from 29 to 33.
        let colour = if x < 32 { [200, 40, 40] } else { [40, 60, 180] };
        rgba.extend(colour);
        rgba.push(255u8);
        rgb.extend(colour.map(|c| f32::from(c) / 255.0));
        mask.push(((x as f32 - 29.0) / 4.0).clamp(0.0, 1.0));
    }
    let mut fitting = Fitting::default();
    let fitted = values(fitting.fit(&rgb, &mask, width), &rgba);
    let row = &fitted[16 * width..17 * width];
    assert!(row[31] < 0.5 && row[32] > 0.5, "{:?}", &row[26..38]);
    // The step is steeper than it was, and away from it nothing changes.
    assert!(row[32] - row[31] > 0.35, "{:?}", &row[26..38]);
    assert!(row[10].abs() < 0.01 && (row[60] - 1.0).abs() < 0.01);
}

#[test]
fn half_precision_numbers() {
    for v in [0.0, 1.0, -1.0, 0.5, 3.75, -127.5, 65504.0] {
        assert_eq!(from_half(half(v)), v);
    }
    assert!((from_half(half(0.1)) - 0.1).abs() < 1e-4);
    assert_eq!(from_half(half(1e9)), 65504.0);
    assert_eq!(half(1e-8), 0);
}

#[test]
fn the_edge_never_reaches_the_solid_parts() {
    for threshold in [0.0, 5.0, 50.0, 95.0, 100.0] {
        for softness in [0.0, 40.0, 100.0] {
            let (low, high) = edge(threshold, softness);
            assert!(low > 0.0 && high < 1.0 && high > low, "{low} {high}");
        }
    }
    let (low, high) = edge(50.0, 0.0);
    assert!(high - low < 0.03);
}

#[test]
fn a_busy_gpu_gets_more_time() {
    let mut pace = Pace::default();
    assert_eq!(pace.frames(), 1);
    for _ in 0..10 {
        pace.took(3.0);
    }
    assert_eq!(pace.frames(), 4);
    for _ in 0..299 {
        pace.took(0.05);
    }
    assert_eq!(pace.frames(), 4);
    pace.took(0.05);
    assert_eq!(pace.frames(), 3);
    for _ in 0..2000 {
        pace.took(0.05);
    }
    assert_eq!(pace.frames(), 1);
}

#[test]
fn the_blur_grows_with_its_strength_not_with_the_resolution() {
    let (small, weak) = blur_steps((1920, 1080), 10.0);
    let (_, strong) = blur_steps((1920, 1080), 100.0);
    assert_eq!(small, (320, 180));
    assert!(strong.0 > weak.0 * 3.0);
    let (small, same) = blur_steps((3840, 2160), 100.0);
    assert_eq!(small, (320, 180));
    assert!((same.0 - strong.0).abs() < 1e-6);
    // As far down as across.
    assert!((strong.0 * 1920.0 - strong.1 * 1080.0).abs() < 1e-3);
}

/// The worker makes a mask of a picture and ends when told to.
#[test]
fn the_worker_works_and_stops() {
    let shared = Arc::new(Shared::default());
    let worker = std::thread::spawn({
        let shared = shared.clone();
        move || shared.work()
    });
    let (rgba, _) = figure::figure(256, 144, 0.0);
    let job = Job {
        view: View::Wide,
        rgba,
        time: 1,
        smoothing: 0.5,
        first: true,
    };
    shared.desk().job = Some((job, 7));
    shared.wake.notify_one();
    let started = Instant::now();
    let mask = loop {
        if let Some(mask) = shared.desk().mask.take() {
            break mask;
        }
        assert!(started.elapsed().as_secs() < 30, "no mask");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!((mask.after, mask.fit.len()), (7, 256 * 144));
    shared.desk().stop = true;
    shared.wake.notify_one();
    worker.join().unwrap();
}
