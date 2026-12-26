//! Le personnage qui change en cours de partie : ce qu'il prend, ce qu'il gagne, ce qu'il apprend.
//!
//! Trois tables se répondent. La fiche ([`Character`]) garde l'acquis, la machine à scripts applique
//! ce qui passe, et `current` est leur somme : ce que le Pip-Boy montre et que les serrures testent.
//! [`App::settle_body`] les remet d'accord à chaque image.
//!
//! [`Character`]: crate::game::character::Character

use winit::keyboard::KeyCode;

use crate::App;
use crate::formats::esm::dialogue::{Compare, Operand};
use crate::game::chargen::printf;
use crate::game::character::{SKILLS, SPECIAL};
use crate::game::levelup::{self, Gauge, Kind, LevelUp, LevelView, LineView, PERK_EVERY, Pick, Step};
use crate::game::menu::Screen;
use crate::game::pipboy::status;
use crate::game::script::{Taken, actor_value_code};

/// Le numéro d'une compétence de [`SKILLS`], celui que les scripts et les conditions emploient.
fn skill_code(rank: usize) -> u32 {
    actor_value_code(SKILLS[rank].editor_id).unwrap_or(0)
}

/// Le rang d'une compétence par son numéro. `BigGuns` (33) n'en a plus.
pub(crate) fn skill_rank(code: u32) -> Option<usize> {
    (0..SKILLS.len()).find(|&rank| skill_code(rank) == code)
}

impl App {
    // --- La fiche et le corps --------------------------------------------------------------------

    /// Reprend de la machine les points de vie, qu'un repas ou un script a pu changer, et refait la
    /// fiche si un effet commence ou cesse.
    pub(crate) fn settle_body(&mut self) {
        if let Some(health) = self.scene.machine.player_vitals() {
            self.character.health = health.min(self.character.max_health);
        }
        if *self.scene.machine.modifiers() != self.applied {
            self.sync_player_values();
        }
    }

    /// Un gain définitif demandé par un script ou un livre.
    pub(crate) fn raise(&mut self, code: u32, by: f32) {
        self.settle_body();
        match (code, skill_rank(code)) {
            (5..=11, _) => {
                self.character.raise_special(&self.game_data, code as usize - 5, by as i32);
            }
            // Un script ne reprend que les points placés, jamais ce qui vient du S.P.E.C.I.A.L. : à la
            // sortie de Goodsprings, `SetAV Barter 0` veut dire « on refait le personnage ».
            (_, Some(rank)) => {
                let spent = i32::from(self.character.spent[rank]);
                self.character.raise_skill(rank, (by as i32).max(-spent.max(0)));
            }
            _ => return,
        }
        self.sync_player_values();
    }

    /// Prend un objet du sac : remède, nourriture ou livre. Rend `false` s'il ne se consomme pas.
    pub(crate) fn take(&mut self, item: u32) -> bool {
        let Some(taken) = self.scene.machine.consume(item) else { return false };
        let name = self.scene.contents.names.get(&item).cloned().unwrap_or_default();
        match taken {
            Taken::Done { sound: 0 } => self.audio.play_interface("uimenuok"),
            Taken::Done { sound } => self.audio.play_at(sound, self.player.feet),
            Taken::IntactLimbs => {
                self.audio.play_interface("uimenucancel");
                self.tell("Aucun membre à soigner.".to_string());
            }
            Taken::FullHealth => {
                self.audio.play_interface("uimenucancel");
                let text = self.game_data.text("sFullHealth", "Vous êtes déjà en pleine santé.").to_string();
                self.tell(text);
            }
            Taken::Read { skill, by } => {
                self.audio.play_interface("uimenuok");
                let label = self.value_name(skill);
                let text = self.game_data.text("sSkillIncreasedNum", "%s - augmentation de %d").replace("%s", &label);
                self.tell(printf(&text, &[by as usize]));
            }
        }
        self.settle_body();
        self.apply_script_effects();
        println!(
            "[Joueur] {name} : {}/{} PV, {} rads.",
            self.character.health.round(),
            self.character.max_health.round(),
            self.scene.machine.player_rads().round()
        );
        true
    }

    /// Sur la page « État », le XML donne S au stimpak et E à la trousse de médecin, puis A au RadAway et
    /// X au Rad-X sur celle des radiations.
    pub(crate) fn pipboy_body_key(&mut self, code: KeyCode) -> bool {
        let view = self.menu.pipboy_view();
        if self.menu.screen != Screen::Pipboy || (view.tab, view.sub) != (0, 0) {
            return false;
        }
        let key = match (view.row, code) {
            (status::CONDITION, KeyCode::KeyS) => "stimpak",
            (status::CONDITION, KeyCode::KeyE) => "nvdoctorbag",
            (status::RADIATION, KeyCode::KeyA) => "radaway",
            (status::RADIATION, KeyCode::KeyX) => "radx",
            _ => return false,
        };
        match self.scene.contents.forms_by_name.get(key).copied() {
            Some(item) if self.take(item) => {}
            _ => self.audio.play_interface("uimenucancel"),
        }
        true
    }

    /// Le nom d'une caractéristique ou d'une compétence, dans la langue du jeu.
    fn value_name(&self, code: u32) -> String {
        let esm = &self.game_data;
        match (code, skill_rank(code)) {
            (5..=11, _) => {
                let special = SPECIAL[code as usize - 5];
                esm.actor_value(special.editor_id(), special.fallback_name()).to_string()
            }
            (_, Some(rank)) => esm.actor_value(SKILLS[rank].editor_id, SKILLS[rank].fallback_name).to_string(),
            _ => String::new(),
        }
    }

    // --- La montée de niveau ---------------------------------------------------------------------

    /// Ouvre l'écran quand le joueur a de quoi monter, ou un point promis à placer.
    ///
    /// Le jeu attend un moment calme : ni conversation, ni menu, ni personne qui l'attaque.
    pub(crate) fn tick_growth(&mut self) {
        if self.levelup.is_some()
            || !self.world_loaded
            || !self.controls_allowed
            || self.scene.machine.player().staged
            || self.character.health <= 0.0
            || self.wake.is_some()
            // La file du V.A.T.S. finit de se jouer d'abord.
            || self.playback.is_some()
            || self.talk_menu_open()
            || self.hud_events.announcing_xp()
        {
            return;
        }
        let machine = &self.scene.machine;
        let (special, tags) = machine.owed_points();
        if !machine.level_due() && special == 0 && tags == 0 {
            return;
        }
        let player = machine.player_form();
        if machine.fighters().iter().any(|&(_, target)| target == player) {
            return;
        }
        // Les points promis d'abord : « Entraînement intensif » se place avant le niveau suivant.
        let menu = if special > 0 {
            let gauges = (0..SPECIAL.len()).map(|i| self.gauge(self.character.special[i], self.current.special[i])).collect();
            LevelUp::new(Kind::Special, self.character.level, special, gauges, 10, Vec::new())
        } else if tags > 0 {
            let picks = (0..SKILLS.len())
                .filter(|rank| !self.character.tags.contains(rank))
                .map(|rank| Pick { id: rank as u32, open: true })
                .collect();
            LevelUp::new(Kind::Tag, self.character.level, 0, Vec::new(), 100, picks)
        } else {
            let level = self.character.level + 1;
            let points = self.scene.machine.skill_points(level);
            let gauges = (0..SKILLS.len()).map(|i| self.gauge(self.character.skills[i], self.current.skills[i])).collect();
            let picks = if level % PERK_EVERY == 0 { self.perk_picks(level, &[]) } else { Vec::new() };
            self.audio.play_interface("uilevelup");
            println!("[Joueur] Niveau {level} : {points} points de compétence.");
            LevelUp::new(Kind::Level, level, points, gauges, 100, picks)
        };
        self.levelup = Some(menu);
        self.set_mouse_capture(false);
    }

    fn gauge(&self, base: u8, now: u8) -> Gauge {
        Gauge { base, extra: i32::from(now) - i32::from(base), added: 0 }
    }

    /// Les aptitudes qu'on peut encore prendre, à portée d'abord, puis les autres, grisées, par niveau
    /// requis.
    fn perk_picks(&mut self, level: u32, gains: &[(u32, f32)]) -> Vec<Pick> {
        let mut picks = Vec::new();
        for (&id, perk) in &self.game_data.perks {
            // Celles de niveau 0 récompensent un défi (« Écraseur d'insectes ») : elles ne se choisissent pas.
            if perk.is_trait || !perk.playable || perk.hidden || perk.name.is_empty() || perk.min_level == 0 {
                continue;
            }
            if self.scene.machine.player().perks.get(&id).copied().unwrap_or(0) >= perk.ranks.max(1) {
                continue;
            }
            let open = level >= u32::from(perk.min_level) && self.scene.machine.can_take(id, level, gains);
            // L'autre sexe a sa propre version de l'aptitude (« Tombeur », « Veuve noire »).
            if !open && self.other_sex(id) {
                continue;
            }
            picks.push((!open, if open { 0 } else { perk.min_level }, perk.name.as_str(), id));
        }
        picks.sort_unstable();
        picks.into_iter().map(|(closed, .., id)| Pick { id, open: !closed }).collect()
    }

    fn requirements(&self, perk: u32) -> &[crate::formats::esm::dialogue::Condition] {
        self.scene.contents.magic.perks.get(&perk).map_or(&[], |p| &p.requirements[..])
    }

    /// L'aptitude est réservée à l'autre sexe (`GetIsSex`, 70).
    fn other_sex(&self, perk: u32) -> bool {
        let female = u32::from(self.scene.machine.player().female);
        self.requirements(perk).iter().any(|c| c.function == 70 && c.params[0] != female)
    }

    /// « Req. Niveau 8, Armes à feu 45 », puis le degré pour une aptitude qui en a plusieurs.
    fn perk_terms(&self, id: u32) -> String {
        let esm = &self.game_data;
        let Some(perk) = esm.perks.get(&id) else { return String::new() };
        let mut terms = Vec::new();
        if perk.min_level > 1 {
            terms.push(format!("{} {}", esm.text("sStatsLVLAbbrev", "Niveau"), perk.min_level));
        }
        for condition in self.requirements(id) {
            if let (495, Operand::Number(value)) = (condition.function, condition.operand) {
                let name = self.value_name(condition.params[0]);
                terms.push(match condition.compare {
                    Compare::Less | Compare::LessOrEqual => format!("{name} < {value}"),
                    _ => format!("{name} {value}"),
                });
            }
        }
        let mut out = String::new();
        if !terms.is_empty() {
            out = format!("{} {}", esm.text("sRequirementsText", "Req.").trim(), terms.join(", "));
        }
        if perk.ranks > 1 {
            let next = self.scene.machine.player().perks.get(&id).copied().unwrap_or(0) + 1;
            out += &format!("\n{} {next}/{}", esm.text("sRanksText", "Degrés").trim(), perk.ranks);
        }
        out
    }

    pub(crate) fn level_view(&self) -> Option<LevelView> {
        let menu = self.levelup.as_ref()?;
        let esm = &self.game_data;
        let (placed, wanted) = menu.progress();
        let left = wanted.saturating_sub(placed) as usize;
        let value = |code: u32| {
            let editor_id = match skill_rank(code) {
                Some(rank) => SKILLS[rank].editor_id,
                None => SPECIAL[(code as usize - 5).min(6)].editor_id(),
            };
            esm.actor_values.get(&editor_id.to_lowercase()).map(|v| (v.icon.clone(), v.description.clone()))
        };
        let code = |row: usize| if menu.kind == Kind::Special { 5 + row as u32 } else { skill_code(row) };
        let (rows, described) = if menu.page == 0 {
            let rows = menu
                .gauges
                .iter()
                .enumerate()
                .map(|(row, g)| LineView {
                    label: self.value_name(code(row)),
                    gauge: Some((f32::from(g.base), g.extra as f32, f32::from(g.added))),
                    ..Default::default()
                })
                .collect();
            (rows, value(code(menu.row())))
        } else {
            let label = |id: u32| match menu.kind {
                Kind::Tag => self.value_name(skill_code(id as usize)),
                _ => esm.perks.get(&id).map(|p| p.name.clone()).unwrap_or_default(),
            };
            let rows = menu
                .picks
                .iter()
                .map(|pick| LineView {
                    label: label(pick.id),
                    selected: menu.picked == Some(pick.id),
                    dimmed: !pick.open,
                    ..Default::default()
                })
                .collect();
            let described = menu.picks.get(menu.row()).and_then(|pick| match menu.kind {
                Kind::Tag => value(skill_code(pick.id as usize)),
                _ => esm.perks.get(&pick.id).map(|p| {
                    let terms = self.perk_terms(pick.id);
                    let gap = if terms.is_empty() { "" } else { "\n\n" };
                    (p.icon.clone(), format!("{terms}{gap}{}", p.description))
                }),
            });
            (rows, described)
        };
        let counter = match (menu.kind, menu.page, left) {
            (_, _, 0) => String::new(),
            (Kind::Tag, ..) => printf(esm.text("sSkillsCount", "Spécialiser %d compétence"), &[left]),
            // Le plugin n'a pas de texte pour ces points-là : celui du testeur de VIGUEUR.
            (Kind::Special, ..) => format!("S.P.E.C.I.A.L. : {left}"),
            (_, 0, 1) => esm.text("sLevelUpSkillCounter", "AFFECTER 1 POINT DE COMPÉTENCE").to_string(),
            (_, 0, n) => printf(esm.text("sLevelUpSkillCounterPl", "AFFECTER %d POINTS DE COMPÉTENCE"), &[n]),
            _ => esm.text("sLevelUpPerkCounter", "CHOISIR 1 APTITUDE").to_string(),
        };
        let title = match menu.kind {
            Kind::Level => printf(esm.text("sLevelUpTitleText", "BIENVENUE AU NIVEAU %d"), &[menu.level as usize]),
            Kind::Special => "S.P.E.C.I.A.L.".to_string(),
            Kind::Tag => esm.text("sStatsSkills", "Compétences").to_uppercase(),
        };
        let (icon, description) = described.unwrap_or_default();
        Some(LevelView {
            title,
            page: menu.page,
            last_page: if menu.kind == Kind::Tag { 1 } else { menu.last_page() },
            back: menu.page == 1 && !menu.gauges.is_empty(),
            rows,
            cap: f32::from(menu.cap),
            cursor: menu.row(),
            icon,
            description,
            counter,
            placed,
            wanted,
        })
    }

    /// Une touche, tant que l'écran est ouvert : les flèches pour la liste et les points, Entrée pour
    /// cocher, et les lettres du fichier — `R` rétablir, `A` continuer, `E` revenir. Ce sont des
    /// touches physiques : sur un clavier français, `A` est le Q, et le jeu écrit bien « Q) ».
    pub(crate) fn level_key(&mut self, code: KeyCode) -> bool {
        let Some(menu) = self.levelup.as_mut() else { return false };
        match code {
            KeyCode::ArrowUp | KeyCode::KeyW | KeyCode::ArrowDown | KeyCode::KeyS | KeyCode::PageUp | KeyCode::PageDown => {
                let up = matches!(code, KeyCode::ArrowUp | KeyCode::KeyW | KeyCode::PageUp);
                menu.move_cursor(if up { -1 } else { 1 });
                self.audio.play_interface("uimenufocus");
            }
            KeyCode::ArrowLeft | KeyCode::ArrowRight => {
                let step = menu.adjust(if code == KeyCode::ArrowLeft { -1 } else { 1 });
                self.level_step(step);
            }
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => {
                // Sur les points, Entrée ajoute ; sur les aptitudes, elle coche.
                let what = if menu.page == 0 { levelup::MORE + menu.row() } else { menu.row() };
                self.level_press(what);
            }
            KeyCode::KeyR => self.level_press(levelup::RESET),
            KeyCode::KeyA | KeyCode::Tab => self.level_press(levelup::CONTINUE),
            KeyCode::KeyE => self.level_press(levelup::BACK),
            KeyCode::F2 => self.screenshot(),
            _ => {}
        }
        true
    }

    pub(crate) fn level_click(&mut self) -> bool {
        if self.levelup.is_none() {
            return false;
        }
        if let Some(what) = self.menu.talk_at(self.cursor) {
            self.level_press(what);
        }
        true
    }

    pub(crate) fn level_hover(&mut self) -> bool {
        let Some(menu) = self.levelup.as_mut() else { return false };
        if let Some(what) = self.menu.talk_at(self.cursor) {
            match what {
                levelup::RESET..levelup::LESS => {}
                _ => menu.hover(what % levelup::RESET),
            }
        }
        true
    }

    fn level_press(&mut self, what: usize) {
        if let Some(menu) = self.levelup.as_mut() {
            let step = menu.press(what);
            self.level_step(step);
        }
    }

    fn level_step(&mut self, step: Step) {
        self.audio.play_interface(match step {
            Step::Refused => "uimenucancel",
            Step::Changed => "uimenuprevnext",
            Step::Turned | Step::Done => "uimenuok",
        });
        match step {
            // Les points qu'on vient de placer peuvent ouvrir une aptitude, ou en refermer une.
            Step::Turned => {
                let Some(mut menu) = self.levelup.take() else { return };
                if menu.page == 1 && menu.kind == Kind::Level {
                    let gains: Vec<(u32, f32)> =
                        menu.gauges.iter().enumerate().map(|(rank, g)| (skill_code(rank), f32::from(g.added))).collect();
                    menu.picks = self.perk_picks(menu.level, &gains);
                    menu.picked = menu.picked.filter(|&id| menu.picks.iter().any(|p| p.id == id && p.open));
                }
                self.levelup = Some(menu);
            }
            Step::Done => {
                if let Some(menu) = self.levelup.take() {
                    self.apply_level(menu);
                    self.after_talk(true);
                }
            }
            _ => {}
        }
    }

    /// Porte sur la fiche ce que le joueur a validé.
    fn apply_level(&mut self, menu: LevelUp) {
        self.settle_body();
        match menu.kind {
            Kind::Level => {
                self.character.level = menu.level;
                for (rank, gauge) in menu.gauges.iter().enumerate() {
                    self.character.raise_skill(rank, i32::from(gauge.added));
                }
                self.sync_player_values();
                if let Some(perk) = menu.picked {
                    let name = self.game_data.perks.get(&perk).map_or("?", |p| p.name.as_str());
                    println!("[Joueur] Aptitude : {name}.");
                    self.scene.machine.add_perk(perk);
                }
            }
            Kind::Special => {
                for (index, gauge) in menu.gauges.iter().enumerate().filter(|(_, g)| g.added > 0) {
                    self.character.raise_special(&self.game_data, index, i32::from(gauge.added));
                }
                self.scene.machine.settle_points(true);
            }
            Kind::Tag => {
                if let Some(rank) = menu.picked {
                    let mut tags = self.character.tags.clone();
                    tags.push(rank as usize);
                    self.character = self.character.rebuilt(&self.game_data, self.character.special, &tags);
                    self.scene.machine.tag_skills(tags.iter().map(|&t| skill_code(t)).collect());
                }
                self.scene.machine.settle_points(false);
            }
        }
        self.sync_player_values();
    }
}
