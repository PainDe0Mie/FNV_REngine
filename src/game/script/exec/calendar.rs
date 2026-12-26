//! L'heure et la date, telles que les scripts les lisent et les écrivent.
//!
//! `GameHour`, `GameDay`, `GameMonth`, `GameYear` et `GameDaysPassed` sont des globales du plugin, et 687
//! lignes de script les citent : boutiques qui ferment, rendez-vous, délais de livraison. Or l'horloge est
//! au ciel. Chaque tour recopie donc le ciel dans les globales, et ce qu'un script y a écrit entre deux
//! tours repart vers le ciel.

use super::*;

const NAMES: [&str; 5] = ["gamehour", "gamedayspassed", "gameday", "gamemonth", "gameyear"];
const HOUR: usize = 0;
const PASSED: usize = 1;
const DAY: usize = 2;
const MONTH: usize = 3;
const YEAR: usize = 4;

/// Le numéro du menu d'attente, celui des dix blocs `begin MenuMode 1012`.
const REST_MENU: &str = "1012";

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Calendar {
    /// Le dernier jour compté dans la date.
    day: Option<u32>,
    /// Ce que le dernier tour a écrit dans l'heure et les jours écoulés : un écart vient d'un script.
    #[serde(skip)]
    told: Option<[f32; 2]>,
    /// Le joueur dort, et non pas attend.
    #[serde(skip)]
    asleep: bool,
    /// Un script vient de le réveiller.
    #[serde(skip)]
    woken: bool,
}

/// Le calendrier du jeu compte les mois depuis zéro, et ignore les années bissextiles.
fn month_length(month: i32) -> i32 {
    match month {
        1 => 28,
        3 | 5 | 8 | 10 => 30,
        _ => 31,
    }
}

/// La date, `days` jours plus tard.
fn later([mut day, mut month, mut year]: [i32; 3], days: u32) -> [i32; 3] {
    day += days as i32;
    while day > month_length(month) {
        day -= month_length(month);
        month += 1;
        if month > 11 {
            (month, year) = (0, year + 1);
        }
    }
    [day, month, year]
}

impl Machine {
    fn clock_rank(&self, which: usize) -> Option<usize> {
        self.global_names.iter().position(|name| name.eq_ignore_ascii_case(NAMES[which]))
    }

    /// Une globale du calendrier, ou la valeur de départ du plugin si aucun script ne la cite.
    fn dated(&self, which: usize) -> f32 {
        self.clock_rank(which).map_or([9.5, 0.0, 19.0, 9.0, 2281.0][which], |rank| self.globals[rank])
    }

    fn date_it(&mut self, which: usize, value: f32) {
        if let Some(rank) = self.clock_rank(which) {
            self.globals[rank] = value;
        }
    }

    /// Accorde les globales au ciel. Ce qu'un script a changé depuis le tour précédent l'emporte.
    pub(super) fn tick_calendar(&mut self) {
        if let Some([hour, passed]) = self.calendar.told {
            let (new_hour, new_passed) = (self.dated(HOUR), self.dated(PASSED));
            if new_hour != hour || new_passed != passed {
                // `Set GameHour to 5` puis `Set GameDaysPassed to GameDaysPassed + 1` : le jour vient de l'un,
                // l'heure de l'autre. Une heure au-delà de 24 tombe le lendemain.
                let mut days = new_passed.floor() + new_hour / 24.0;
                if new_hour == hour {
                    days = new_passed;
                }
                let days = days.max(0.0);
                self.now.days = days;
                self.now.hour = days.fract() * 24.0;
                self.effects.push(Effect::Clock(days));
            }
        }
        let today = self.now.days.floor().max(0.0) as u32;
        // La date du plugin est celle de son propre jour de départ : le cinquième, dans New Vegas.
        let start = self.dated(PASSED).max(0.0) as u32;
        let since = today.saturating_sub(self.calendar.day.unwrap_or(start));
        if since > 0 {
            let date = later([DAY, MONTH, YEAR].map(|which| self.dated(which) as i32), since);
            for (which, value) in [DAY, MONTH, YEAR].into_iter().zip(date) {
                self.date_it(which, value as f32);
            }
        }
        self.calendar.day = Some(today);
        self.date_it(HOUR, self.now.hour);
        self.date_it(PASSED, self.now.days);
        self.calendar.told = Some([self.dated(HOUR), self.dated(PASSED)]);
    }

    /// Le jour, le mois compté depuis zéro, et l'année.
    pub fn date(&self) -> [i32; 3] {
        [DAY, MONTH, YEAR].map(|which| self.dated(which) as i32)
    }

    /// Une heure de jeu passe d'un coup, à attendre ou à dormir : `seconds` de temps réel pour les effets
    /// des drogues, et les blocs de menu du lit comme des quêtes. Rend `false` si un script réveille le joueur.
    pub fn pass_hour(&mut self, bed: u32, asleep: bool, seconds: f32) -> bool {
        self.calendar.asleep = asleep;
        self.calendar.woken = false;
        self.tick_body(seconds);
        if asleep {
            self.sleep_off(1.0);
        }
        if bed != 0 {
            self.menu_mode(bed, REST_MENU, self.player_form);
        }
        let quests: Vec<u32> = self.quests.iter().filter(|(_, q)| q.running).map(|(&form, _)| form).collect();
        for quest in quests {
            self.menu_mode(quest, REST_MENU, 0);
        }
        self.calendar.asleep = false;
        !std::mem::take(&mut self.calendar.woken)
    }

    /// Du temps passe pour le corps du joueur : drogues, poisons, soins.
    pub fn elapse(&mut self, seconds: f32) {
        self.tick_body(seconds);
    }

    /// Le joueur dort-il en ce moment ?
    pub(super) fn sleeps(&self) -> bool {
        self.calendar.asleep
    }

    /// Une bonne nuit rend toute la santé, et remet les membres d'aplomb sauf en mode Hardcore.
    pub fn rested(&mut self) {
        if let Some(max) = self.max_health(self.player_form) {
            self.change(body::HEALTH, max);
        }
        if !self.player.hardcore {
            self.restore_limbs(f32::MAX);
        }
        self.refresh_body();
    }

    pub(super) fn call_calendar(&mut self, func: Func, on: u32, values: &[Value]) -> Value {
        let num = |i: usize| values.get(i).map_or(0.0, |v| v.number());
        match func {
            Func::IsPcSleeping => return Value::of(self.calendar.asleep),
            Func::WakeUpPc => self.calendar.woken = true,
            // Le premier argument dit s'il s'agit de dormir ; sans lui, on attend.
            Func::ShowSleepWaitMenu => {
                let bed = if on == self.player_form { 0 } else { on };
                self.effects.push(Effect::Rest { bed, asleep: num(0) != 0.0 });
            }
            Func::SetPcSleepHours => self.effects.push(Effect::Slept(num(0).clamp(0.0, 24.0) as u32)),
            _ => {}
        }
        Value::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_date_rolls_over_months_and_years() {
        assert_eq!(later([19, 9, 2281], 1), [20, 9, 2281]);
        assert_eq!(later([31, 9, 2281], 1), [1, 10, 2281], "du 31 octobre au 1er novembre");
        assert_eq!(later([30, 10, 2281], 1), [1, 11, 2281]);
        assert_eq!(later([31, 11, 2281], 60), [1, 2, 2282], "janvier et février passés");
    }

    fn clock(source: &str, variables: &[&str]) -> Machine {
        let mut esm = EsmContents::default();
        for (name, value) in NAMES.iter().zip([9.5, 0.0, 19.0, 9.0, 2281.0]) {
            esm.globals.insert(name.to_string(), value);
        }
        let script = esm::Script {
            editor_id: "S".into(),
            kind: esm::ScriptKind::Quest,
            source: source.into(),
            variables: variables.iter().map(|v| v.to_string()).collect(),
            indices: Vec::new(),
        };
        esm.scripts.insert(1, script);
        esm.object_scripts.insert(60, 1);
        esm.quests.insert(60, esm::Quest {
            editor_id: "Q".into(), name: String::new(), script: 1, start_enabled: true, repeats: false, priority: 0,
            delay: 0.01, stages: vec![], objectives: vec![],
        });
        Machine::load(&esm)
    }

    #[test]
    fn scripts_read_the_clock_of_the_sky() {
        let mut m = clock(
            "scn S\nfloat seen\nfloat day\nbegin GameMode\nset seen to GameHour\nset day to GameDay\nif seen < 0\n\
             set GameMonth to GameMonth\nset GameYear to GameYear\nset GameDaysPassed to GameDaysPassed\nendif\nend\n",
            &["seen", "day"],
        );
        m.tick(Frame { delta: 1.0, hour: 20.0, days: 2.0 + 20.0 / 24.0, ..Default::default() });
        assert_eq!(m.local(60, "seen"), 20.0);
        assert_eq!(m.local(60, "day"), 21.0, "deux jours après le 19");
        assert_eq!(m.date(), [21, 9, 2281]);
        m.tick(Frame { delta: 1.0, hour: 20.1, days: 2.0 + 20.1 / 24.0, ..Default::default() });
        assert!(m.drain_effects().iter().all(|e| !matches!(e, Effect::Clock(_))), "lire l'heure ne la change pas");
    }

    #[test]
    fn a_script_that_sets_the_hour_moves_the_sky() {
        let mut m = clock(
            "scn S\nshort done\nbegin GameMode\nif done == 0\nset GameHour to 5\nset GameDaysPassed to GameDaysPassed + 1\n\
             set GameDay to GameDay\nset done to 1\nendif\nend\n",
            &["done"],
        );
        let at = Frame { delta: 1.0, hour: 18.0, days: 3.75, ..Default::default() };
        m.tick(at);
        m.tick(at);
        let set = m.drain_effects().into_iter().find_map(|e| if let Effect::Clock(days) = e { Some(days) } else { None });
        let days = set.expect("le ciel doit suivre");
        assert!((days - (4.0 + 5.0 / 24.0)).abs() < 1e-4, "{days}");
        assert_eq!(m.date(), [23, 9, 2281]);
    }
}
