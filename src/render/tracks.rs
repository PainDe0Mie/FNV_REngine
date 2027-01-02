//! Le pas laisse son empreinte sur la terre et le sable. Le son et le dessin partagent
//! le même appui. On ne conserve ni copie de la carte ni texture supplémentaire.

use super::*;
use crate::game::terrain::HeightField;
use std::collections::VecDeque;

pub(super) const LIMIT: usize = 24;
const LIFE: f32 = 18.0;
const REACH: f32 = 900.0;

/// `soft` : la part de sable et de terre que le sol fin montre là. Le jeu range le sable des rives avec la
/// pierre ; c'est ce qu'on voit qui doit se marquer.
///
/// Une semelle mesure près de trente centimètres. Le rectangle laisse un peu de place au bord.
fn sole(field: &HeightField, soft: [f32; 2], feet: V, yaw: f32, left: bool) -> Option<Sprite> {
    if !feet.iter().all(|f| f.is_finite()) || !yaw.is_finite() {
        return None;
    }
    // Un plancher au-dessus du sable ou le tablier d'un pont ne laisse rien en dessous.
    if (field.height_at(feet[0], feet[1])? - feet[2]).abs() > 3. {
        return None;
    }
    let sign = if left { -1. } else { 1. };
    let (s, c) = yaw.sin_cos();
    let right = [s, -c, 0.];
    let start = along(along(feet, right, 6. * sign), UP, 20.);
    let (depth, n, material) = field.ray(start, [0., 0., -1.], 40.)?;
    let pressure = match material? {
        2 => 0.55,  // terre
        18 => 0.76, // sable
        _ if soft[0] + soft[1] > 0.4 => (0.76 * soft[0] + 0.55 * soft[1]).min(0.76),
        _ => return None,
    };
    let at = along(start, UP, -depth);
    // Ouvrir un peu le pied vers l'extérieur, les deux axes dans le plan du triangle touché.
    let forward = unit(cross(n, right));
    let v = unit(along(forward, cross(forward, n), sign * 0.10));
    let u = scale(cross(v, n), 5.4);
    let v = scale(v, 11.8);
    if n[2] < 0.78 {
        return None;
    }
    // Au sommet d'une crête, ne pas suspendre la moitié de la semelle dans le vide.
    for axis in [u, v] {
        for offset in [-1., 1.] {
            let p = along(at, axis, offset);
            if (field.surface_at(p[0], p[1])? - p[2]).abs() > 0.65 {
                return None;
            }
        }
    }
    Some(Sprite {
        centre: along(at, n, 0.16),
        u,
        v,
        tint: [0.030, 0.019, 0.011, pressure],
        shape: Shape::Sole as u8 as f32,
        seed: sign * (1. + (at[0] * 0.17 + at[1] * 0.31).fract().abs()),
    })
}

#[derive(Default)]
pub(super) struct Tracks(VecDeque<(Sprite, f32)>);

impl Tracks {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn carry(&mut self, seam: &super::super::windows::Seam) {
        for (print, _) in &mut self.0 {
            (print.centre, print.u, print.v) = (seam.carry(print.centre), seam.outward(print.u), seam.outward(print.v));
        }
    }

    fn add(&mut self, print: Sprite) {
        if self.0.len() == LIMIT {
            self.0.pop_front();
        }
        self.0.push_back((print, 0.));
    }

    pub(super) fn advance(&mut self, dt: f32) {
        self.0.retain_mut(|(_, age)| {
            *age += dt;
            *age < LIFE
        });
    }

    pub(super) fn sprites(&self, camera: &Camera, out: &mut Vec<Sprite>) {
        if self.0.is_empty() {
            return;
        }
        let frustum = camera.frustum();
        for &(mut mark, age) in &self.0 {
            let d = super::super::distance2(mark.centre, camera.position).sqrt();
            if d < REACH && frustum.intersects_sphere(mark.centre, 14.) {
                mark.tint[3] *= (1. - age / LIFE).powi(2) * ((REACH - d) / 250.).min(1.);
                out.push(mark);
            }
        }
    }
}

impl Renderer {
    pub(crate) fn leave_print(&mut self, field: &HeightField, feet: V, facing: f32, left: bool, shod: bool) {
        if let Some(mut mark) = sole(field, self.soft(feet), feet, facing, left) {
            if !shod {
                mark.shape = Shape::Barefoot as u8 as f32;
            }
            self.effects.bursts.tracks.add(mark);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::LAND_GRID;

    fn slope() -> HeightField {
        let mut field = HeightField::default();
        let heights = std::array::from_fn(|_| std::array::from_fn::<_, LAND_GRID, _>(|c| c as f32 * 16.));
        field.insert((0, 0), &heights);
        field.set_materials((0, 0), [2, 18, 19, 4]);
        field
    }

    #[test]
    fn both_feet_lie_on_the_slope_and_stop_at_pavement() {
        let field = slope();
        let at = [400., 380., 50.];
        for left in [true, false] {
            let footprint = sole(&field, [0.0; 2], at, 0., left).unwrap();
            assert_eq!(footprint.centre[1] > at[1], left);
            assert_eq!(footprint.seed < 0., left);
            let toe = along(footprint.centre, footprint.v, 1.);
            let gap = toe[2] - field.surface_at(toe[0], toe[1]).unwrap();
            assert!((0.1..0.25).contains(&gap));
        }
        assert!(sole(&field, [0.0; 2], [2400., 600., 300.], 1., true).is_some());
        assert!(sole(&field, [0.0; 2], [400., 2400., 50.], 0., true).is_none());
        assert!(sole(&field, [0.0; 2], [400., 380., 60.], 0., true).is_none());
        // Le sable qu'une rive dépose sur une roche se marque, la roche nue non.
        assert!(sole(&field, [0.9, 0.0], [400., 2400., 50.], 0., true).is_some());
        assert!(sole(&field, [0.2, 0.0], [400., 2400., 50.], 0., true).is_none());
    }

    #[test]
    fn painted_paving_stops_the_mark_even_over_dirt() {
        let mut field = slope();
        let at = [420., 420., 52.5];
        let left = sole(&field, [0.0; 2], at, 0., true).unwrap();
        field.paint((0, 0), 0, 19, [3, 3, 2, 2], Box::new([255; 4]));
        assert!(sole(&field, [0.0; 2], at, 0., true).is_none());
        field.paint((0, 0), 1, 18, [3, 3, 2, 2], Box::new([255; 4]));
        let sand = sole(&field, [0.0; 2], at, 0., true).unwrap();
        assert!(sand.tint[3] > left.tint[3]);
    }

    #[test]
    fn prints_fade_in_place_and_do_not_follow_the_camera() {
        let mut tracks = Tracks::default();
        let mark = sole(&slope(), [0.0; 2], [400., 380., 50.], 0., true).unwrap();
        tracks.add(mark);
        let mut camera = Camera::spawn([100., 380., 68.], 16. / 9., 4096.);
        camera.yaw = 0.;
        camera.pitch = 0.;
        let mut shown = Vec::new();
        tracks.advance(LIFE * 0.5);
        tracks.sprites(&camera, &mut shown);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].centre, mark.centre);
        assert_eq!(shown[0].tint[3], mark.tint[3] * 0.25);
        shown.clear();
        camera.position[0] -= REACH;
        tracks.sprites(&camera, &mut shown);
        assert!(shown.is_empty());
    }

    #[test]
    fn footprints_expire_without_displacing_impacts() {
        let mut effects = Bursts::default();
        let print = sole(&slope(), [0.0; 2], [400., 380., 50.], 0., true).unwrap();
        effects.emit(Effect::Stone, [0.; 3], UP, 0., true);
        for _ in 0..LIMIT + 3 {
            effects.tracks.add(print);
        }
        assert_eq!(effects.tracks.0.len(), LIMIT);
        assert_eq!(effects.events.len(), 1);
        effects.advance(LIFE);
        assert!(effects.tracks.0.is_empty());
        effects.tracks.add(print);
        effects.clear();
        assert!(effects.tracks.0.is_empty());
    }
}
