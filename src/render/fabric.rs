//! Le grain des habits et des cheveux, vu de près.
//!
//! Une tenue du jeu tient dans une image pour tout le corps : à la distance d'une conversation, un texel
//! couvre deux millimètres et une chemise n'est plus qu'un aplat. Trois images de relief y remettent ce que
//! la peau avait déjà (voir [`super::skin::grain`]) : la trame d'une toile, les plis d'un cuir, les mèches
//! d'une chevelure. Elles partagent le tableau du sol, donc aucune liaison nouvelle.

use super::soil::random;

/// Ce que l'image couvre, en unités : quatorze centimètres.
pub(super) const SPAN: f32 = 10.0;
/// Fils par côté : deux millimètres chacun. À un seul, un fil tenait dans un pixel dès deux pas de distance.
const THREADS: i32 = 64;
/// Bosses d'un cuir par côté.
const PEBBLES: i32 = 44;
/// Mèches par côté, à deux échelles.
const STRANDS: [i32; 2] = [97, 29];

/// Un bruit lissé dont les cases n'ont pas la même taille en largeur et en hauteur.
fn streak(u: f32, v: f32, [wide, tall]: [i32; 2], seed: u32) -> f32 {
    let (x, y) = (u.rem_euclid(1.0) * wide as f32, v.rem_euclid(1.0) * tall as f32);
    let fade = |t: f32| t * t * (3.0 - 2.0 * t);
    let (s, t) = (fade(x.fract()), fade(y.fract()));
    let at = |dx: i32, dy: i32| random((x as i32 + dx) % wide, (y as i32 + dy) % tall, seed);
    let low = at(0, 0) + (at(1, 0) - at(0, 0)) * s;
    let high = at(0, 1) + (at(1, 1) - at(0, 1)) * s;
    low + (high - low) * t
}

fn image(side: usize, of: impl Fn(f32, f32) -> (f32, f32)) -> (Vec<f32>, Vec<f32>) {
    (0..side * side).map(|i| of((i % side) as f32 / side as f32, (i / side) as f32 / side as f32)).unzip()
}

/// Une toile : chaque fil passe dessus, puis dessous. Aucun n'a tout à fait la grosseur ni la teinte du voisin.
pub(super) fn weave(side: usize) -> (Vec<f32>, Vec<f32>) {
    image(side, |u, v| {
        // Les fils ne sont pas tendus au cordeau.
        let (x, y) = (
            u * THREADS as f32 + 0.5 * streak(u, v, [5, 7], 121),
            v * THREADS as f32 + 0.5 * streak(u, v, [7, 5], 122),
        );
        let thread = |across: f32, along: f32, seed: u32| {
            let rank = (across.floor() as i32).rem_euclid(THREADS);
            let round = (1.0 - (2.0 * across.fract() - 1.0).powi(2)).max(0.0).sqrt();
            let over = 0.5 + 0.5 * (std::f32::consts::PI * (along + rank as f32)).cos();
            let thick = 0.75 + 0.5 * random(rank, 0, seed);
            (round * (0.35 + 0.65 * over) * thick, random(rank, 1, seed))
        };
        let (warp, weft) = (thread(x, y - 0.5, 123), thread(y, x + 0.5, 124));
        let (top, own) = if warp.0 > weft.0 { warp } else { weft };
        (0.060 * top, (0.45 * own + 0.55 * streak(u, v, [9, 9], 125)).clamp(0.0, 1.0))
    })
}

/// Un cuir : des bosses arrondies que séparent de fins plis, et quelques craquelures plus longues.
pub(super) fn leather(side: usize) -> (Vec<f32>, Vec<f32>) {
    image(side, |u, v| {
        let bend = [streak(u, v, [6, 6], 131), streak(u, v, [6, 6], 132)];
        let (x, y) = (u * PEBBLES as f32 + 1.2 * bend[0], v * PEBBLES as f32 + 1.2 * bend[1]);
        let (cx, cy) = (x.floor() as i32, y.floor() as i32);
        let (mut first, mut second, mut own) = (f32::MAX, f32::MAX, 0.0);
        for (dx, dy) in (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (dx, dy))) {
            let cell = [(cx + dx).rem_euclid(PEBBLES), (cy + dy).rem_euclid(PEBBLES)];
            let at = |a: i32, seed| a as f32 + 0.1 + 0.8 * random(cell[0], cell[1], seed);
            let far = (at(cx + dx, 133) - x).hypot(at(cy + dy, 134) - y);
            if far < first {
                (second, first, own) = (first, far, random(cell[0], cell[1], 135));
            } else {
                second = second.min(far);
            }
        }
        let edge = ((second - first) / 0.35).clamp(0.0, 1.0);
        let crack = (1.0 - (streak(u, v, [5, 8], 136) - 0.5).abs() / 0.035).max(0.0);
        let height = 0.055 * edge * (2.0 - edge) * (0.7 + 0.3 * own) - 0.035 * crack;
        (height + 0.037, 0.4 * own + 0.6 * streak(u, v, [8, 8], 137))
    })
}

/// Des mèches couchées dans le sens de la hauteur, celui où les coiffures du jeu peignent les leurs.
pub(super) fn strands(side: usize) -> (Vec<f32>, Vec<f32>) {
    image(side, |u, v| {
        let drift = u + 0.035 * (streak(u, v, [4, 3], 141) - 0.5);
        let fine = streak(drift, v, [STRANDS[0], 3], 142);
        let broad = streak(drift, v, [STRANDS[1], 2], 143);
        (0.030 * fine + 0.080 * broad, 0.5 * fine + 0.5 * broad)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chaque image se répète sans couture, et ses pentes restent celles d'un grain, pas d'une râpe.
    #[test]
    fn each_grain_tiles_and_stays_gentle() {
        const SIDE: usize = 256;
        for (name, make) in [("toile", weave as fn(usize) -> _), ("cuir", leather), ("mèches", strands)] {
            let (heights, tones) = make(SIDE);
            let step = |a: usize, b: usize| (heights[a] - heights[b]).abs();
            let inside = (0..SIDE * SIDE).filter(|i| i % SIDE > 0).map(|i| step(i, i - 1)).fold(0.0, f32::max);
            let below = (0..SIDE * (SIDE - 1)).map(|i| step(i, i + SIDE)).fold(0.0, f32::max);
            let across = (0..SIDE).map(|y| step(y * SIDE, y * SIDE + SIDE - 1)).fold(0.0, f32::max);
            let under = (0..SIDE).map(|x| step(x, SIDE * (SIDE - 1) + x)).fold(0.0, f32::max);
            assert!(across <= 1.05 * inside && under <= 1.05 * below, "{name} : couture {across} {under}, dedans {inside} {below}");
            let (low, high) = heights.iter().fold((f32::MAX, f32::MIN), |(l, h), &v| (l.min(v), h.max(v)));
            assert!(low >= -1e-6 && (0.05..0.12).contains(&(high - low)), "{name} : {low} à {high}");
            assert!(tones.iter().all(|t| (0.0..=1.0).contains(t)), "{name}");
            let mean = tones.iter().sum::<f32>() / tones.len() as f32;
            assert!((mean - 0.5).abs() < 0.06, "{name} : teinte moyenne {mean}");
        }
    }
}
