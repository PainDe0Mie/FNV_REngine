//! La survie : ce qui s'accumule dans le corps du joueur, et ce que ça lui coûte.
//!
//! Les radiations vont de 0 à 1000, comme la soif, la faim et le manque de sommeil du mode Hardcore
//! ([`super::hardcore`]). Tous les 200 points, le plugin a une capacité qui affaiblit : `radiation200` à
//! `radiation800`, puis `radiation1000`, qui tue. On les applique telles quelles ; seuls les seuils sont
//! à l'exécutable, et leurs noms les donnent.
//!
//! D'où viennent les radiations, hors de ce qu'on avale (voir [`super::body`]) :
//!
//! - les repères du plugin ([`Marker`]) et ce que laissent certaines explosions, par seconde ;
//! - l'eau où l'on marche ou nage : `fWadeRadiationDamageMult` et `fSwimRadiationDamageMult` (0,1) de ce
//!   que donnerait une gorgée, chaque seconde. Le jeu ne nomme que ces deux facteurs : que la gorgée en
//!   soit la base est une déduction.

use std::collections::HashMap;
use std::sync::Arc;

use super::{Effect, EsmContents, Machine, PlayerState, feats::stat};
use crate::formats::esm::explosion::Fallout;
use crate::formats::esm::radiation::Marker;

/// Les numéros des caractéristiques où un mal s'accumule, de 0 à 1000.
pub mod felt {
    pub const RADS: u32 = 54;
    pub const THIRST: u32 = 73;
    pub const HUNGER: u32 = 74;
    pub const SLEEP: u32 = 75;
}
use felt::RADS;

/// Ce qui sépare deux paliers, et le palier qui tue.
const STEP: f32 = 200.0;
const DEADLY: usize = 5;
/// Le compteur du HUD reste un peu après la dernière dose, puis s'efface en une seconde.
const LINGER: f32 = 3.0;

/// Un mal à paliers : sa valeur d'acteur, et comment le plugin nomme ses capacités et ses messages.
struct Ill {
    code: u32,
    spells: &'static str,
    texts: &'static str,
}

const ILLS: [Ill; 4] = [
    Ill { code: RADS, spells: "radiation", texts: "sRadiation" },
    Ill { code: felt::THIRST, spells: "dehydration", texts: "sDehydration" },
    Ill { code: felt::HUNGER, spells: "starvation", texts: "sHunger" },
    Ill { code: felt::SLEEP, spells: "sleepdeprivation", texts: "sSleepDeprevation" },
];

/// Ce que le jeu dit quand un palier est franchi.
#[derive(Default)]
struct Words {
    worse: String,
    better: String,
    cured: String,
    /// « Vous êtes maintenant malade de : », suivi du nom de la capacité. Les radiations seules l'ont.
    sick: String,
}

/// Un nuage radioactif qui se dissipe.
struct Cloud {
    here: u32,
    at: [f32; 3],
    fallout: Fallout,
    left: f32,
}

/// Le compteur de radiations du HUD.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Geiger {
    /// Les radiations accumulées, de 0 à 1000.
    pub level: f32,
    /// Ce qu'on vient d'en prendre, par seconde.
    pub rate: f32,
    pub alpha: f32,
    /// Plus rien n'arrive : le compteur se tait avant de s'effacer.
    pub fading: bool,
}

/// Le palier d'un mal, de 0 à 5. Les besoins ne comptent qu'en mode Hardcore.
fn stage(player: &PlayerState, code: u32) -> usize {
    if code != RADS && !player.hardcore {
        return 0;
    }
    let value = player.values.get(&code).copied().unwrap_or(0.0);
    ((value / STEP).floor().max(0.0) as usize).min(DEADLY)
}

/// La capacité qui affaiblit le joueur au palier qu'il a atteint, ou 0.
pub fn ailment(esm: &EsmContents, player: &PlayerState, code: u32) -> u32 {
    let Some(ill) = ILLS.iter().find(|ill| ill.code == code) else { return 0 };
    let name = format!("{}{}", ill.spells, 200 * stage(player, code));
    esm.forms_by_name.get(&name).copied().unwrap_or(0)
}

#[derive(Default)]
struct Meter {
    before: Option<f32>,
    sum: f32,
    since: f32,
    rate: f32,
    left: f32,
}

impl Meter {
    /// Compte ce que le joueur a pris, seconde par seconde : une dose avalée d'un coup vaut son total.
    fn read(&mut self, rads: f32, ambient: f32, dt: f32) {
        let gained = (rads - self.before.replace(rads).unwrap_or(rads)).max(0.0);
        self.left = (self.left - dt).max(0.0);
        if gained > 0.0 {
            if self.left <= 0.0 {
                (self.sum, self.since) = (0.0, 0.0);
                self.rate = ambient.max(gained);
            }
            self.left = LINGER;
        }
        self.sum += gained;
        self.since += dt;
        if self.since >= 1.0 {
            if self.sum > 0.0 {
                self.rate = self.sum / self.since;
            }
            (self.sum, self.since) = (0.0, 0.0);
        }
    }
}

/// Ce qui entoure le joueur. Rien ne s'en sauvegarde.
#[derive(Default)]
pub(super) struct Exposure {
    markers: Arc<Vec<Marker>>,
    /// Les repères de chaque lieu, par rang.
    by_place: HashMap<u32, Vec<usize>>,
    clouds: Vec<Cloud>,
    /// L'eau où baigne le joueur (`WATR`), et s'il y nage.
    bath: Option<(u32, bool)>,
    spells: [[u32; DEADLY]; ILLS.len()],
    words: [Words; ILLS.len()],
    /// Le palier déjà annoncé de chaque mal. Absent au chargement : on ne le redit pas.
    told: [Option<usize>; ILLS.len()],
    meter: Meter,
}

impl Exposure {
    pub(super) fn new(esm: &EsmContents) -> Self {
        let mut by_place: HashMap<u32, Vec<usize>> = HashMap::new();
        for (rank, marker) in esm.radiation.iter().enumerate() {
            let place = match marker.world {
                0 => marker.cell,
                world if esm.interiors.get(&world).is_some_and(|cell| cell.open) => world,
                _ => 0,
            };
            by_place.entry(place).or_default().push(rank);
        }
        let spell = |name: String| esm.forms_by_name.get(&name).copied().unwrap_or(0);
        let text = |ill: &Ill, end: &str| esm.text(&format!("{}{end}", ill.texts), "").to_string();
        Self {
            markers: esm.radiation.clone(),
            by_place,
            spells: std::array::from_fn(|ill| std::array::from_fn(|k| spell(format!("{}{}", ILLS[ill].spells, 200 * (k + 1))))),
            words: std::array::from_fn(|ill| Words {
                worse: text(&ILLS[ill], "Increase"),
                better: text(&ILLS[ill], "Decrease"),
                cured: text(&ILLS[ill], "NotSick"),
                sick: text(&ILLS[ill], "Sick"),
            }),
            ..Default::default()
        }
    }

    /// Une partie reprise : rien autour du joueur ne vient de l'ancienne.
    pub(super) fn forget(&mut self) {
        self.clouds.clear();
        self.bath = None;
        self.meter = Default::default();
        self.forget_stages();
    }

    /// Les paliers du moment ne sont plus une nouvelle.
    pub(super) fn forget_stages(&mut self) {
        self.told = Default::default();
    }
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>().sqrt()
}

impl Machine {
    pub(super) fn stage_of(&self, code: u32) -> usize {
        stage(&self.player, code)
    }

    /// Les capacités des paliers atteints, qui affaiblissent le joueur tant qu'il y reste.
    pub(super) fn ailments(&self) -> impl Iterator<Item = u32> + '_ {
        ILLS.iter().enumerate().filter_map(|(ill, i)| {
            let stage = stage(&self.player, i.code);
            (1..DEADLY).contains(&stage).then(|| self.exposure.spells[ill][stage - 1]).filter(|&spell| spell != 0)
        })
    }

    /// Ce que prend par seconde quelqu'un qui se tient là où est le joueur, avant toute résistance.
    pub fn radiation_here(&self) -> f32 {
        let (here, at) = (self.now.here, self.now.player);
        let posted = self.exposure.by_place.get(&here).into_iter().flatten().map(|&rank| &self.exposure.markers[rank]);
        let ground: f32 = posted.filter(|m| self.is_enabled(m.form)).map(|m| m.at(distance(m.position, at))).sum();
        let air: f32 = self.exposure.clouds.iter().filter(|cloud| cloud.here == here)
            .map(|c| c.fallout.rads * (c.left / c.fallout.lasts) * (1.0 - distance(c.at, at) / c.fallout.radius).clamp(0.0, 1.0))
            .sum();
        let water = self.exposure.bath.map_or(0.0, |(kind, swimming)| {
            let mult = if swimming { "fswimradiationdamagemult" } else { "fwaderadiationdamagemult" };
            self.rads_in(kind) * self.settings.get(mult).copied().unwrap_or(0.1)
        });
        (ground + air) * self.settings.get("fradiationaccumulationrate").copied().unwrap_or(1.0) + water
    }

    /// Les radiations d'une gorgée de cette eau.
    fn rads_in(&self, water: u32) -> f32 {
        let magic = &self.body.magic;
        let doses = magic.waters.get(&water).and_then(|spell| magic.spells.get(spell)).into_iter().flatten();
        doses.filter(|d| magic.kinds.get(&d.kind).is_some_and(|k| k.value == RADS as i32 && k.harms))
            .map(|d| d.magnitude * d.duration.max(1.0)).sum()
    }

    /// L'eau où baigne le joueur, et s'il y nage.
    pub fn bathe(&mut self, bath: Option<(u32, bool)>) {
        self.exposure.bath = bath;
    }

    /// Une explosion laisse un nuage là où est le joueur.
    pub fn irradiate(&mut self, at: [f32; 3], fallout: Fallout) {
        let here = self.now.here;
        self.exposure.clouds.push(Cloud { here, at, fallout, left: fallout.lasts });
    }

    /// Cette eau se boit-elle ?
    pub fn drinkable(&self, water: u32) -> bool {
        self.body.magic.waters.contains_key(&water)
    }

    /// Le joueur boit à même la rivière.
    pub fn drink(&mut self, water: u32) -> bool {
        let Some(&spell) = self.body.magic.waters.get(&water) else { return false };
        self.budget = self.ceiling;
        self.cast_on_player(spell);
        self.tally(stat::WATER, 1.0);
        true
    }

    pub fn geiger(&self) -> Geiger {
        let Meter { rate, left, .. } = self.exposure.meter;
        Geiger { level: self.player_rads(), rate, alpha: left.min(1.0), fading: left < LINGER - 1.0 }
    }

    /// Du temps passe : ce qui s'accumule, et les paliers qu'il fait franchir.
    pub(super) fn tick_survival(&mut self, dt: f32) {
        if self.is_dead(self.player_form) {
            return;
        }
        let ambient = self.radiation_here();
        let rads = self.player_rads();
        self.exposure.meter.before.get_or_insert(rads);
        if ambient > 0.0 {
            self.change(RADS, -ambient * dt);
        }
        for cloud in &mut self.exposure.clouds {
            cloud.left -= dt;
        }
        self.exposure.clouds.retain(|cloud| cloud.left > 0.0);
        let rads = self.player_rads();
        self.exposure.meter.read(rads, ambient, dt);
        self.tick_needs(dt);
        self.tell_stages();
    }

    /// Annonce les paliers franchis depuis le tour précédent. Le dernier tue.
    fn tell_stages(&mut self) {
        for (ill, Ill { code, .. }) in ILLS.iter().enumerate() {
            let stage = stage(&self.player, *code);
            if stage == DEADLY {
                self.cast_on_player(self.exposure.spells[ill][DEADLY - 1]);
            }
            let Some(before) = self.exposure.told[ill].replace(stage).filter(|&before| before != stage) else { continue };
            let words = &self.exposure.words[ill];
            let line = match stage {
                0 => words.cured.clone(),
                _ if stage < before => words.better.clone(),
                _ if before == 0 && !words.sick.is_empty() => {
                    let name = self.names.get(&self.exposure.spells[ill][stage - 1]).map_or("", String::as_str);
                    format!("{} {name}", words.sick.trim_end())
                }
                _ => words.worse.clone(),
            };
            if !line.trim().is_empty() {
                self.effects.push(Effect::Message(line));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::magic::{Dose, EffectKind, Magic};
    use super::super::Frame;

    const MARKER: u32 = 0x40;
    const RIVER: u32 = 0x50;
    const SUIT: u32 = 0x60;

    fn sick_world() -> EsmContents {
        let mut magic = Magic::default();
        let kind = |value, recovers, harms| EffectKind { value, recovers, harms, ..Default::default() };
        magic.kinds.extend([(1, kind(7, true, true)), (2, kind(16, false, true)), (3, kind(54, false, true)), (4, kind(20, true, false))]);
        let dose = |kind, magnitude| Dose { kind, magnitude, ..Default::default() };
        for k in 1..=4u32 {
            magic.spells.insert(200 * k, vec![dose(1, k as f32)]);
        }
        magic.spells.insert(1000, vec![dose(2, 10000.0)]);
        magic.spells.insert(9, vec![dose(3, 20.0)]);
        magic.waters.insert(RIVER, 9);
        magic.spells.insert(8, vec![dose(4, 50.0)]);
        magic.worn.insert(SUIT, 8);
        let mut esm = EsmContents { magic: Arc::new(magic), ..Default::default() };
        esm.radiation = Arc::new(vec![Marker { form: MARKER, world: 5, cell: 0, position: [0.0; 3], radius: 100.0, rads: 40.0 }]);
        for k in 1..=5 {
            esm.forms_by_name.insert(format!("radiation{}", 200 * k), 200 * k);
        }
        for (name, text) in [("increase", "plus"), ("decrease", "moins"), ("notsick", "guéri"), ("sick", "malade de :")] {
            esm.texts.insert(format!("sradiation{name}"), text.into());
        }
        esm.names.insert(200, "nausée".into());
        esm
    }

    fn machine() -> Machine {
        let mut m = Machine::load(&sick_world());
        m.sync_health(1, 100.0, 100.0);
        m.set_actor_value(7, 1.0);
        m
    }

    fn step(m: &mut Machine, x: f32, dt: f32) {
        m.tick(Frame { delta: dt, player: [x, 0.0, 0.0], ..Default::default() });
    }

    fn said(m: &mut Machine) -> Vec<String> {
        m.drain_effects().into_iter().filter_map(|e| if let Effect::Message(text) = e { Some(text) } else { None }).collect()
    }

    #[test]
    fn a_marker_burns_less_at_its_edge_and_only_where_it_stands() {
        let mut m = machine();
        step(&mut m, 50.0, 1.0);
        assert_eq!(m.player_rads(), 20.0);
        assert_eq!(m.geiger(), Geiger { level: 20.0, rate: 20.0, alpha: 1.0, fading: false });
        step(&mut m, 100.0, 1.0);
        assert_eq!(m.player_rads(), 20.0);
        m.tick(Frame { delta: 1.0, here: 7, ..Default::default() });
        assert_eq!(m.player_rads(), 20.0, "une pièce close partage les coordonnées, pas les radiations");
        for _ in 0..3 {
            step(&mut m, 500.0, 1.0);
        }
        assert_eq!(m.geiger().alpha, 0.0);
    }

    #[test]
    fn endurance_and_a_suit_keep_radiation_out() {
        let mut m = machine();
        m.set_actor_value(7, 6.0);
        step(&mut m, 0.0, 1.0);
        assert!((m.player_rads() - 36.0).abs() < 1e-3, "10 % à 6 d'Endurance");
        m.player.worn.push(SUIT);
        m.refresh_body();
        step(&mut m, 0.0, 1.0);
        assert!((m.player_rads() - 52.0).abs() < 1e-3, "60 % avec la combinaison");
    }

    #[test]
    fn water_irradiates_who_wades_and_more_who_drinks() {
        let mut m = machine();
        m.bathe(Some((RIVER, true)));
        step(&mut m, 500.0, 1.0);
        assert_eq!(m.player_rads(), 2.0);
        m.bathe(None);
        assert!(m.drink(RIVER) && !m.drink(1));
        assert_eq!(m.player_rads(), 22.0);
    }

    #[test]
    fn a_cloud_thins_out() {
        let mut m = machine();
        step(&mut m, 500.0, 0.1);
        m.irradiate([500.0, 0.0, 0.0], Fallout { rads: 10.0, lasts: 2.0, radius: 50.0 });
        for _ in 0..4 {
            step(&mut m, 500.0, 1.0);
        }
        assert_eq!(m.player_rads(), 15.0, "10 puis 5");
    }

    #[test]
    fn each_step_weakens_and_the_last_one_kills() {
        let mut m = machine();
        step(&mut m, 500.0, 0.1);
        m.change(RADS, -200.0);
        step(&mut m, 500.0, 0.1);
        assert_eq!(said(&mut m), ["malade de : nausée"]);
        assert_eq!(m.modifiers().get(7), -1.0);
        m.change(RADS, -200.0);
        step(&mut m, 500.0, 0.1);
        assert_eq!((said(&mut m), m.modifiers().get(7)), (vec!["plus".to_string()], -2.0));

        let saved = serde_json::to_string(&m.snapshot()).unwrap();
        let mut m = machine();
        m.restore(serde_json::from_str(&saved).unwrap());
        step(&mut m, 500.0, 0.1);
        assert_eq!((said(&mut m), m.modifiers().get(7)), (vec![], -2.0), "le malaise revient, pas son annonce");

        m.change(RADS, 250.0);
        step(&mut m, 500.0, 0.1);
        assert_eq!((said(&mut m), m.modifiers().get(7)), (vec!["guéri".to_string()], 0.0));
        m.change(RADS, -1000.0);
        step(&mut m, 500.0, 0.1);
        assert_eq!(m.player_vitals(), Some(0.0));
    }

    /// Sur le vrai plugin : les cinq capacités, les repères et leur lieu, l'eau du Colorado, les
    /// vêtements plombés, et ce qui soigne.
    #[test]
    #[ignore = "nécessite FalloutNV.esm"]
    fn installed_radiation_sickness() {
        let esm = crate::formats::esm::load(&crate::vfs::installed_data().join("FalloutNV.esm")).unwrap();
        let id = |name: &str| esm.forms_by_name[name];
        assert_eq!(esm.radiation.len(), 119);
        let mut m = Machine::load(&esm);
        m.sync_health(1, 100.0, 100.0);
        m.set_actor_value(7, 1.0);
        assert!(m.exposure.spells[0].iter().all(|&spell| spell != 0));
        step(&mut m, 0.0, 0.1);
        said(&mut m);
        m.change(RADS, -400.0);
        step(&mut m, 0.0, 0.1);
        assert_eq!((m.modifiers().get(7), m.modifiers().get(10)), (-2.0, -1.0));
        let line = said(&mut m).join("|");
        assert!(line.contains("malade de") && line.ends_with("par rad."), "{line}");

        // Au centre d'un repère, on prend ce qu'il dit.
        let marker = esm.radiation.iter().find(|r| r.world == 0 && m.is_enabled(r.form)).unwrap();
        m.tick(Frame { delta: 0.0, here: marker.cell, player: marker.position, ..Default::default() });
        assert!(m.radiation_here() >= marker.rads);

        let river = id("d5terriblewater20r4h");
        assert_eq!(m.rads_in(river), 20.0);
        m.give(id("radaway"), 1);
        m.consume(id("radaway"));
        m.tick(Frame { delta: 60.0, ..Default::default() });
        assert!(m.player_rads() < 360.0, "{}", m.player_rads());
        m.player.worn.push(id("armorradiationsuit"));
        m.refresh_body();
        assert_eq!(m.modifiers().get(20), 30.0);
        m.give(id("radx"), 1);
        m.consume(id("radx"));
        assert!(m.modifiers().get(20) > 30.0);

        assert!(esm.explosions[&id("fatmannukeexplosion")].fallout.is_some());
    }
}
