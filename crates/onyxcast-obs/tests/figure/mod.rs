//! A drawn person in front of a drawn room, for the background removal
//! tests: simple shapes with soft shading, enough for the model to see
//! someone sitting in front of a camera.

/// The picture (RGBA) and which pixels belong to the person. `shift` moves
/// the person sideways, as a part of the width.
pub fn figure(width: usize, height: usize, shift: f32) -> (Vec<u8>, Vec<bool>) {
    let mut rgba = Vec::with_capacity(width * height * 4);
    let mut person = Vec::with_capacity(width * height);
    for i in 0..width * height {
        // From the middle, in heights of the picture.
        let x = ((i % width) as f32 + 0.5 - width as f32 / 2.0) / height as f32
            - shift * width as f32 / height as f32;
        let y = ((i / width) as f32 + 0.5) / height as f32;
        let part = body(x, y);
        let colour = part.unwrap_or_else(|| room((i % width) as f32 / height as f32, y));
        rgba.extend(colour.map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8));
        rgba.push(255);
        person.push(part.is_some());
    }
    (rgba, person)
}

/// How far inside an ellipse: 1 in the middle, 0 at its edge.
fn ellipse(x: f32, y: f32, middle: (f32, f32), radius: (f32, f32)) -> f32 {
    let (dx, dy) = ((x - middle.0) / radius.0, (y - middle.1) / radius.1);
    1.0 - (dx * dx + dy * dy).sqrt()
}

fn shade(colour: [f32; 3], light: f32) -> [f32; 3] {
    colour.map(|c| c * light)
}

/// The person's colour here, if there is something of them.
fn body(x: f32, y: f32) -> Option<[f32; 3]> {
    let skin = [0.86, 0.66, 0.54];
    let hair = [0.20, 0.13, 0.09];
    // Light from the left.
    let light = 0.95 - x * 0.7;
    let face = ellipse(x, y, (0.0, 0.40), (0.125, 0.175));
    let head = ellipse(x, y, (0.0, 0.36), (0.150, 0.190));
    if face > 0.0 && y > 0.29 + x.abs() * 0.25 {
        for side in [-1.0, 1.0] {
            if ellipse(x, y, (0.048 * side, 0.385), (0.016, 0.009)) > 0.0 {
                return Some([0.12, 0.10, 0.10]);
            }
            if ellipse(x, y, (0.048 * side, 0.385), (0.024, 0.013)) > 0.0 {
                return Some([0.95, 0.95, 0.95]);
            }
            if ellipse(x, y, (0.050 * side, 0.355), (0.030, 0.007)) > 0.0 {
                return Some(hair);
            }
        }
        if ellipse(x, y, (0.0, 0.490), (0.040, 0.012)) > 0.0 {
            return Some([0.70, 0.35, 0.33]);
        }
        if ellipse(x, y, (0.006, 0.430), (0.014, 0.035)) > 0.0 {
            return Some(shade(skin, light * 0.88));
        }
        return Some(shade(skin, light * (0.80 + 0.25 * face.min(0.8))));
    }
    if head > 0.0 && y < 0.44 {
        return Some(shade(hair, light * (0.8 + head)));
    }
    if x.abs() < 0.062 && (0.50..0.66).contains(&y) {
        return Some(shade(skin, light * 0.75));
    }
    // Shoulders and chest in a blue shirt.
    let top = 0.62 + (x.abs() * 1.9).powi(3) * 0.55 + x.abs() * 0.12;
    if y > top && x.abs() < 0.40 {
        let fold = 0.06 * (x * 40.0).sin() * (y * 9.0).cos();
        return Some(shade([0.17, 0.27, 0.48], light + fold));
    }
    None
}

/// A wall with a shelf and a window.
fn room(x: f32, y: f32) -> [f32; 3] {
    if (0.10..0.45).contains(&x) && (0.12..0.55).contains(&y) {
        // Books.
        let book = (x * 40.0).floor();
        let colour = [0.45, 0.62, 0.38].map(|c: f32| c + 0.15 * (book * 1.7 + c * 9.0).sin());
        return if (y * 7.0).fract() < 0.12 {
            [0.35, 0.24, 0.16]
        } else {
            colour
        };
    }
    if (1.35..1.65).contains(&x) && (0.10..0.60).contains(&y) {
        return [0.80, 0.88, 0.95];
    }
    [0.72 - 0.12 * y, 0.69 - 0.12 * y, 0.62 - 0.10 * y]
}
