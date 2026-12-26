//! Le mode Hardcore : la soif, la faim et le manque de sommeil.
//!
//! Les trois montent de 0 à 1000 avec le temps qui passe, et affaiblissent par paliers comme les
//! radiations ; voir [`super::survival`]. Le plugin dit combien de secondes réelles prend un point de faim
//! (`fHCStarvationRate`, 25) et de sommeil (`fHCSleepDeprivationRate`, 50). Celui de la soif,
//! `fHCDehydrationRate`, n'y est pas : 10, la valeur de l'exécutable d'après les guides du jeu.
//!
//! Boire, manger et dormir les font redescendre. Ce que valent l'eau et la nourriture est dans le plugin.
//! Ce que vaut une heure de lit ne l'est pas : 60 points, une mesure de joueurs.
//!
//! Le reste du mode tient en peu de règles. Stimpaks et RadAway agissent dans la durée : leurs effets
//! ont deux versions, que la fonction 586 (`IsHardcore`) départage. Dormir ne répare plus les membres, un
//! compagnon à terre est mort, et les munitions pèsent.

use super::survival::felt::{HUNGER, RADS, SLEEP, THIRST};
use super::{Effect, Machine, PlayerState};
use crate::formats::esm::{Item, ItemKind};

/// Ce qui monte, le réglage qui dit à quelle vitesse, et sa valeur usuelle.
const NEEDS: [(u32, &str, f32); 3] = [
    (THIRST, "fhcdehydrationrate", 10.0),
    (HUNGER, "fhcstarvationrate", 25.0),
    (SLEEP, "fhcsleepdeprivationrate", 50.0),
];
/// Ce qu'une heure de sommeil efface.
const REST: f32 = 60.0;
const MOST: f32 = 1000.0;
/// « Bienvenue au mode Hardcore ! » (`HelpHardcoreNeeds`) : un des numéros que l'exécutable se réserve.
const WELCOME: u32 = 0x190;

impl PlayerState {
    /// Le poids d'un objet. Hors du mode Hardcore, les munitions ne pèsent rien.
    pub fn weight_of(&self, item: &Item) -> f32 {
        if item.kind == ItemKind::Ammo && !self.hardcore { 0.0 } else { item.weight }
    }
}

impl Machine {
    /// `SetHardcore`, ou le menu « Jouabilité ».
    pub fn set_hardcore(&mut self, on: bool) {
        if std::mem::replace(&mut self.player.hardcore, on) == on {
            return;
        }
        if on && self.talk.boxes.contains(&WELCOME) {
            self.effects.push(Effect::Ask { message: WELCOME, owner: 0 });
        }
        self.exposure.forget_stages();
        self.refresh_body();
    }

    fn point_every(&self, setting: &str, usual: f32) -> f32 {
        self.settings.get(setting).copied().filter(|&seconds| seconds > 0.0).unwrap_or(usual)
    }

    /// Du temps passe : les besoins montent. Qui dort ne se fatigue pas.
    pub(super) fn tick_needs(&mut self, dt: f32) {
        if !self.player.hardcore {
            return;
        }
        for (code, setting, usual) in NEEDS {
            if code != SLEEP || !self.sleeps() {
                self.change(code, -dt / self.point_every(setting, usual));
            }
        }
    }

    /// Des heures de sommeil.
    pub fn sleep_off(&mut self, hours: f32) {
        self.change(SLEEP, REST * hours);
    }

    /// Le joueur mourrait-il de soif, de faim ou de fatigue avant que ce temps ne soit passé ? Le jeu lui
    /// refuse alors d'attendre, de dormir ou de voyager.
    pub fn would_perish(&self, seconds: f32, asleep: bool) -> bool {
        let value = |code| self.player.values.get(&code).copied().unwrap_or(0.0);
        self.player.hardcore
            && NEEDS.iter().any(|&(code, setting, usual)| {
                (code != SLEEP || !asleep) && value(code) + seconds / self.point_every(setting, usual) >= MOST
            })
    }

    /// Les maux que le HUD signale par leur code : soif, faim, sommeil, radiations, membres.
    pub fn hardships(&self) -> [bool; 5] {
        let sick = |code| self.stage_of(code) > 0;
        let crippled = (25..=30).any(|code| self.player.limb(code) == 0.0);
        [sick(THIRST), sick(HUNGER), sick(SLEEP), sick(RADS), crippled].map(|felt| felt && self.player.hardcore)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{Activation, EsmContents, Frame, esm};

    fn pass(m: &mut Machine, seconds: f32) -> Vec<String> {
        m.tick(Frame { delta: seconds, ..Default::default() });
        let said = m.drain_effects().into_iter();
        said.filter_map(|e| if let Effect::Message(text) = e { Some(text) } else { None }).collect()
    }

    fn need(m: &Machine, code: u32) -> f32 {
        m.player().values.get(&code).copied().unwrap_or(0.0)
    }

    #[test]
    fn needs_only_grow_in_hardcore_and_at_their_own_pace() {
        let mut m = Machine::load(&EsmContents::default());
        m.sync_health(1, 100.0, 100.0);
        pass(&mut m, 1000.0);
        assert_eq!(need(&m, THIRST), 0.0);
        m.set_hardcore(true);
        pass(&mut m, 1000.0);
        assert_eq!([THIRST, HUNGER, SLEEP].map(|code| need(&m, code)), [100.0, 40.0, 20.0]);
        assert_eq!(m.hardships(), [false; 5]);
        pass(&mut m, 1000.0);
        assert_eq!(m.hardships(), [true, false, false, false, false]);
        let mut other = Machine::load(&EsmContents::default());
        other.restore(serde_json::from_str(&serde_json::to_string(&m.snapshot()).unwrap()).unwrap());
        assert!(other.player().hardcore && need(&other, THIRST) == 200.0);
        m.set_hardcore(false);
        assert_eq!(m.hardships(), [false; 5]);
    }

    #[test]
    fn a_bed_rests_but_does_not_mend_limbs() {
        let mut m = Machine::load(&EsmContents::default());
        m.sync_health(1, 100.0, 100.0);
        m.set_hardcore(true);
        m.set_actor_value(SLEEP, 500.0);
        m.set_actor_value(29, 0.0);
        for _ in 0..8 {
            m.pass_hour(0, true, 120.0);
        }
        m.rested();
        assert_eq!((need(&m, SLEEP), need(&m, THIRST)), (20.0, 96.0));
        assert_eq!(m.player().limb(29), 0.0);
        m.set_hardcore(false);
        m.rested();
        assert_eq!(m.player().limb(29), 100.0);
    }

    #[test]
    fn the_game_refuses_a_wait_that_would_kill() {
        let mut m = Machine::load(&EsmContents::default());
        m.set_actor_value(THIRST, 990.0);
        assert!(!m.would_perish(120.0, false));
        m.set_hardcore(true);
        assert!(m.would_perish(120.0, false) && !m.would_perish(90.0, true));
    }

    /// La question de Goodsprings, puis les paliers, l'eau, la nourriture et les remèdes du plugin.
    #[test]
    #[ignore = "nécessite Fallout New Vegas"]
    fn installed_hardcore_mode() {
        let contents = crate::formats::esm::load(&crate::vfs::installed_data().join(crate::DEFAULT_ESM)).unwrap();
        let form = |name: &str| contents.forms_by_name[name];
        let mut m = Machine::load(&contents);
        m.sync_health(1, 100.0, 200.0);
        let (asker, question) = (0x11_f293, 0x11_e661);
        let placed = esm::Reference { form_id: asker, base_id: 0x11_f292, cell_form: 0x42, scale: 1.0, count: 1, ..Default::default() };
        m.place(&placed, contents.object_scripts[&0x11_f292]);
        assert_eq!(m.activate(asker, m.player_form()), Activation::Handled);
        let asked = |m: &mut Machine| -> Vec<u32> {
            m.drain_effects().into_iter().filter_map(|e| if let Effect::Ask { message, .. } = e { Some(message) } else { None }).collect()
        };
        assert_eq!(asked(&mut m), [question]);
        m.answer(asker, 1);
        m.tick(Frame { delta: 0.1, here: 0x42, ..Default::default() });
        assert!(m.player().hardcore, "« Oui » active le mode");
        assert_eq!(asked(&mut m), [WELCOME]);

        // Deux cents points de soif : « Déshydratation mineure », un point d'Endurance.
        m.set_actor_value(THIRST, 199.9);
        pass(&mut m, 0.1);
        let said = pass(&mut m, 5.0);
        assert!(said.iter().any(|line| line.contains("déshydratation a augmenté")), "{said:?}");
        assert_eq!(m.modifiers().get(7), -1.0);

        // Une bouteille d'eau purifiée désaltère de 50 points, un steak nourrit.
        let water = form("waterpurified");
        let thirst = need(&m, THIRST);
        m.give(water, 1);
        m.consume(water);
        pass(&mut m, 0.1);
        assert!((thirst - need(&m, THIRST) - 50.0).abs() < 0.1, "{thirst} puis {}", need(&m, THIRST));
        m.set_actor_value(HUNGER, 300.0);
        let steak = form("bighornersteak");
        m.give(steak, 1);
        m.consume(steak);
        pass(&mut m, 60.0);
        assert!(need(&m, HUNGER) < 300.0, "{}", need(&m, HUNGER));

        // Le stimpak soigne en six secondes.
        m.set_actor_value(16, 50.0);
        m.give(form("stimpak"), 1);
        m.consume(form("stimpak"));
        assert_eq!(m.player_vitals(), Some(50.0));
        pass(&mut m, 3.0);
        let half = m.player_vitals().unwrap();
        pass(&mut m, 3.0);
        let whole = m.player_vitals().unwrap();
        assert!(half > 60.0 && whole > half + 10.0, "{half} puis {whole}");

        // Mille points de faim tuent.
        m.set_actor_value(HUNGER, 999.9);
        pass(&mut m, 30.0);
        assert_eq!(m.player_vitals(), Some(0.0));
    }

    /// Un compagnon à terre se relève, sauf en mode Hardcore.
    #[test]
    #[ignore = "nécessite Fallout New Vegas"]
    fn installed_companions_die_for_good() {
        let contents = crate::formats::esm::load(&crate::vfs::installed_data().join(crate::DEFAULT_ESM)).unwrap();
        let base = contents.forms_by_name["craigboone"];
        let boone = *contents.bases.iter().find(|&(_, &b)| b == base).expect("Boone est posé quelque part").0;
        for hardcore in [false, true] {
            let mut m = Machine::load(&contents);
            m.set_hardcore(hardcore);
            m.call_teammate(boone, true);
            m.strike(boone, 0, 0, 100_000.0);
            assert_eq!(m.is_dead(boone), hardcore);
        }
    }
}
