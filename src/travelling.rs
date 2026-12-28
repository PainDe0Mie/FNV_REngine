//! Une caméra de cinéma : elle passe par des points donnés, à l'heure dite, et le moteur enregistre
//! ce qu'elle voit. `--film` ne sait qu'avancer tout droit en tournant d'un pas égal, ce qui suffit à
//! chercher un scintillement, pas à tourner un plan.
//!
//! Le trajet est un fichier de texte, un point par ligne :
//!
//! ```text
//! # secondes  x  y  z  lacet  tangage  [champ vertical]  [heure du jour]
//! 0    26000 -34000 7750  109  17  50
//! 1.4  26300 -33700 7750  125  15  50
//! ```
//!
//! Une ligne qui commence par `!` donne un ordre de console à l'heure dite : une carte tirée, un geste
//! repris, quelqu'un qui arrive. Avant zéro, il tombe pendant la mise en place :
//!
//! ```text
//! ! -0.5  script TommyToriniREF.playidle SpecialIdleSinging
//! ! 0.2   touche f
//! ```
//!
//! À une table de casino, le trajet ne donne que la durée et le champ : la table a sa propre caméra.
//!
//! Entre deux points, position et angles suivent une courbe qui garde sa vitesse au passage : une
//! suite de segments droits se verrait comme autant d'à-coups. L'heure, elle, fait les accélérés.
use crate::{App, command_result};
use std::path::Path;
use winit::event_loop::ActiveEventLoop;

/// Le cinéma en compte 24, la vidéo de 2010 que ces plans imitent, 30.
const RATE: f32 = 30.0;
/// Images jouées sans être gardées, sur la première pose. L'historique du lissage, les sondes et les
/// ombres se posent pendant ce temps : sans elles, chaque plan s'ouvre sur un bref frémissement.
const SETTLE: usize = 40;
/// Une minute à 1920 × 1080 pèse déjà plusieurs gigaoctets d'images.
const LONGEST: f32 = 60.0;

const FIELDS: usize = 7;

#[derive(Clone, Debug, PartialEq)]
struct Point {
    at: f32,
    /// Position, lacet, tangage, champ, heure.
    values: [Option<f32>; FIELDS],
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Track {
    points: Vec<Point>,
    /// Les ordres et leur seconde, dans l'ordre où les donner.
    cues: Vec<(f32, String)>,
}

/// Ce que la caméra fait à un instant donné.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pose {
    position: [f32; 3],
    yaw: f32,
    pitch: f32,
    field: Option<f32>,
    hour: Option<f32>,
}

impl Track {
    pub(crate) fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("trajet '{}' illisible : {e}", path.display()))?;
        Self::parse(&text)
    }

    fn parse(text: &str) -> Result<Self, String> {
        let mut points: Vec<Point> = Vec::new();
        let mut cues: Vec<(f32, String)> = Vec::new();
        for (rank, line) in text.lines().enumerate() {
            let line = line.trim_start_matches('\u{feff}').split('#').next().unwrap_or_default().trim();
            if let Some(cue) = line.strip_prefix('!') {
                let (at, order) = cue.trim().split_once(char::is_whitespace).unwrap_or_default();
                let at = at.parse::<f32>().ok().filter(|v| v.is_finite())
                    .ok_or_else(|| format!("trajet, ligne {} : ! secondes ordre", rank + 1))?;
                cues.push((at, order.trim().to_string()));
                continue;
            }
            let numbers = line.split_whitespace().map(|word| word.parse::<f32>().ok().filter(|v| v.is_finite()))
                .collect::<Option<Vec<_>>>().ok_or_else(|| format!("trajet, ligne {} : nombre attendu", rank + 1))?;
            if numbers.is_empty() {
                continue;
            }
            if !(6..=FIELDS + 1).contains(&numbers.len()) {
                return Err(format!("trajet, ligne {} : secondes x y z lacet tangage [champ] [heure]", rank + 1));
            }
            let mut values = [None; FIELDS];
            for (slot, &value) in values.iter_mut().zip(&numbers[1..]) {
                *slot = Some(value);
            }
            // Le plus court chemin : de 170° à -170°, la caméra tourne de 20°, pas de 340.
            if let (Some(before), Some(yaw)) = (points.last().and_then(|p| p.values[3]), &mut values[3]) {
                *yaw = before + (*yaw - before + 180.0).rem_euclid(360.0) - 180.0;
            }
            let at = numbers[0];
            if at < 0.0 || at > LONGEST || points.last().is_some_and(|last| at <= last.at) {
                return Err(format!("trajet, ligne {} : les secondes vont en croissant, de 0 à {LONGEST}", rank + 1));
            }
            points.push(Point { at, values });
        }
        match points.is_empty() {
            true => Err("trajet sans aucun point".into()),
            false => {
                cues.sort_by(|a, b| a.0.total_cmp(&b.0));
                Ok(Self { points, cues })
            }
        }
    }

    /// Les images à enregistrer. Un point seul en vaut une.
    fn images(&self) -> usize {
        ((self.points[self.points.len() - 1].at - self.points[0].at) * RATE).round() as usize + 1
    }

    /// Les ordres de console du trajet.
    pub(crate) fn orders(&self) -> impl Iterator<Item = &str> {
        self.cues.iter().map(|(_, order)| order.as_str())
    }

    pub(crate) fn start(&self) -> ([f32; 3], (f32, f32)) {
        let pose = self.pose(self.points[0].at);
        (pose.position, (pose.yaw, pose.pitch))
    }

    fn pose(&self, at: f32) -> Pose {
        let value = |field| self.value(field, at);
        let sure = |field| value(field).unwrap_or(0.0);
        Pose { position: [sure(0), sure(1), sure(2)], yaw: sure(3), pitch: sure(4), field: value(5), hour: value(6) }
    }

    /// Un nombre du trajet. Un champ ou une heure donnés à quelques points seulement se suivent
    /// d'un de ces points à l'autre, comme si les autres lignes n'existaient pas.
    fn value(&self, field: usize, at: f32) -> Option<f32> {
        let known: Vec<(f32, f32)> = self.points.iter().filter_map(|p| Some((p.at, p.values[field]?))).collect();
        let next = known.partition_point(|&(t, _)| t <= at);
        let (Some(&(t0, v0)), Some(&(t1, v1))) = (next.checked_sub(1).and_then(|i| known.get(i)), known.get(next)) else {
            return known.get(next).or(known.last()).map(|&(_, v)| v);
        };
        // Pente au passage d'un point : celle de la corde entre ses deux voisins. Aux deux bouts,
        // celle du segment, pour qu'un trajet à deux points soit une droite à vitesse constante.
        let slope = |rank: usize| {
            let (a, b) = (known[rank.saturating_sub(1)], known[(rank + 1).min(known.len() - 1)]);
            (b.1 - a.1) / (b.0 - a.0)
        };
        let span = t1 - t0;
        let u = (at - t0) / span;
        let (u2, u3) = (u * u, u * u * u);
        Some(
            (2.0 * u3 - 3.0 * u2 + 1.0) * v0 + (u3 - 2.0 * u2 + u) * span * slope(next - 1)
                + (3.0 * u2 - 2.0 * u3) * v1 + (u3 - u2) * span * slope(next),
        )
    }
}

impl App {
    /// Tourne le plan : `nom_0000.png` et suivantes, à 30 par seconde de jeu.
    pub(crate) fn shoot(&mut self, track: &Track, path: &Path, event_loop: &ActiveEventLoop) {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let (width, height) = self.opts.size;
        let count = track.images();
        let mut cues = track.cues.iter().peekable();
        for step in 0..SETTLE + count {
            let number = step.saturating_sub(SETTLE);
            let now = track.points[0].at + (step as f32 - SETTLE as f32) / RATE;
            while let Some((_, order)) = cues.next_if(|cue| cue.0 <= now) {
                self.run_aloud(order, event_loop);
            }
            self.frame(1.0 / RATE);
            self.refresh_interface();
            // À l'écran, une conversation reste visible malgré `tm`, sans quoi on n'en sortirait plus. Un
            // plan n'a pas ce souci, et l'accueil des Tops aborde quiconque approche de son comptoir.
            if self.menus_off && let Some(renderer) = self.renderer.as_mut() {
                self.interface.clear();
                renderer.set_interface(&self.interface);
            }
            let pose = track.pose(track.points[0].at + number as f32 / RATE);
            if let Some(hour) = pose.hour {
                self.scene.sky.set_hour(hour.rem_euclid(24.0));
            }
            let Some(renderer) = self.renderer.as_mut() else { return };
            if pose.hour.is_some() {
                self.scene.sync_atmosphere(renderer);
            }
            if let Some(field) = pose.field {
                renderer.set_field_of_view(field);
            }
            if self.gambling.is_none() {
                renderer.set_camera_pose(pose.position, pose.yaw, pose.pitch);
            }
            let pixels = command_result(renderer.render_to_reel(width, height));
            if step >= SETTLE {
                let image = image::RgbaImage::from_raw(width, height, pixels).expect("dimensions de capture");
                command_result(image.save(path.with_file_name(format!("{stem}_{number:04}.png"))));
            }
        }
        println!("[Main] {count} images du trajet enregistrées à côté de {}.", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shot_passes_through_its_points_without_a_jolt() {
        let track = Track::parse("# un plan\n0 0 0 10 170 0\n1 100 0 10 -170 5 # au virage\n\n3 100 400 10 -90 0\n").unwrap();
        assert_eq!(track.images(), 91);
        assert_eq!(track.pose(1.0).position, [100.0, 0.0, 10.0]);
        assert_eq!((track.pose(0.0).yaw, track.pose(1.0).yaw, track.pose(3.0).yaw), (170.0, 190.0, 270.0));
        // De part et d'autre d'un point, la même vitesse.
        let speed = |a: f32, b: f32| (track.pose(b).position[1] - track.pose(a).position[1]) / (b - a);
        assert!((speed(0.99, 1.0) - speed(1.0, 1.01)).abs() < 8.0, "{} puis {}", speed(0.99, 1.0), speed(1.0, 1.01));
        assert_eq!(track.pose(9.0).position, [100.0, 400.0, 10.0], "au-delà du dernier point, il attend");
        assert_eq!((track.pose(1.0).field, track.pose(1.0).hour), (None, None));
    }

    #[test]
    fn orders_wait_for_their_second_and_leave_the_path_alone() {
        let track = Track::parse("0 0 0 0 0 0\n! 0.5 touche f # une carte\n! -1 script A.playidle B\n1 9 0 0 0 0").unwrap();
        assert_eq!(track.cues, [(-1.0, "script A.playidle B".to_string()), (0.5, "touche f".to_string())]);
        assert_eq!((track.images(), track.pose(1.0).position[0]), (31, 9.0));
        assert!(Track::parse("0 0 0 0 0 0\n! demain touche f").unwrap_err().contains("ligne 2"));
    }

    #[test]
    fn two_points_make_a_straight_line_at_an_even_pace() {
        let track = Track::parse("0 0 0 0 0 0 50 22\n2 200 0 0 0 0 30 30").unwrap();
        for i in 0..=20 {
            let at = i as f32 * 0.1;
            let pose = track.pose(at);
            assert!((pose.position[0] - 100.0 * at).abs() < 1e-3);
            assert!((pose.field.unwrap() - (50.0 - 10.0 * at)).abs() < 1e-3);
            assert!((pose.hour.unwrap() - (22.0 + 4.0 * at)).abs() < 1e-3);
        }
    }

    #[test]
    fn a_broken_track_says_which_line() {
        for (text, wanted) in [
            ("", "aucun point"), ("0 1 2 3 4", "ligne 1"), ("0 1 2 3 4 5\n0 1 2 3 4 5", "ligne 2"),
            ("0 1 2 trois 4 5", "ligne 1"), ("0 1 2 3 4 5 6 7 8", "ligne 1"), ("0 1 2 NaN 4 5", "ligne 1"),
        ] {
            assert!(Track::parse(text).unwrap_err().contains(wanted), "{text}");
        }
    }
}
