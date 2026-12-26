//! Ce qui relie la machine à scripts au monde : les conversations, les volumes de déclenchement,
//! les meubles, et les paquets d'IA que les quêtes font changer.
//!
//! La machine décide — elle exécute le code du plugin — mais ne voit rien : ni où sont les gens,
//! ni ce que le joueur presse. Ce module lui apporte ces faits et applique ce qu'elle demande.
//! Il ne connaît aucune quête : le réveil chez Doc Mitchell n'y est écrit nulle part, il découle
//! de `VCG01` et des scripts qu'elle déclenche.

use winit::keyboard::KeyCode;

use crate::formats::esm::{self, package};
use crate::game::activate::{ResidentAction, resident_action};
use crate::game::script::Pocket;
use crate::game::dialogue::{Cue, Dialogue};
use crate::game::character::{SKILLS, SPECIAL};
use crate::game::script::{Effect, Menu as ScriptMenu, actor_value_code};
use crate::game::chargen::{self, Choice, ChoiceView, Chooser};
use crate::game::talk::{DialogView, MessageView};
use crate::game::vigor::{self, Vigor};
use crate::formats::nif::NifTransform;
use crate::game::reflectron;
use crate::mirror::Mirror;
use crate::render::machine::Machine;
use crate::render::{Renderer, Tucked};
use crate::App;

/// Le modèle du testeur de VIGUEUR que montre `ShowLoveTesterMenu`.
const VIGOR_TESTER: &str = "meshes\\architecture\\goodsprings\\nv_vitomaticvigortester_activate.nif";
/// Le meuble du testeur, dans la pièce. Son modèle et celui de la machine partagent leur repère,
/// et ses propres cartes sont peintes, fixes, là où la machine a les siennes.
const VIGOR_CABINET: &str = "vitomaticvigortester_cabinet";
/// Le milieu des trois rangées de cartes fixes du meuble (`page_0`, le fond des valeurs et le bois
/// qui les borde) : y entre -10,9 et -10,3, z = 92. Le cadre est à y = -6,5, la vitre à -2,2.
fn painted_cards(center: [f32; 3]) -> bool {
    (-11.2..-10.0).contains(&center[1]) && (90.0..94.0).contains(&center[2])
}
/// Où commence la vue sur le testeur : devant le meuble, dont la tablette s'avance à y = 18,6.
const VIGOR_FRONT: f32 = 22.0;
/// Profondeur sous le joueur où l'on pose la machine faute de meuble, en unités : 300 m, sous le
/// sol de toute cellule du jeu — la plus basse, les égouts de Freeside, ne descend pas à 60 m.
const VIGOR_DEPTH: f32 = 20_000.0;
/// Où la caméra regarde la machine, dans le repère du modèle. Les cartes regardent vers +Y ;
/// les deux panneaux vont de z = 60 à 118, les gâchettes LT / RT descendent à z = 47, soit
/// 71 unités de haut à cadrer.
///
/// De loin et au téléobjectif plutôt que de près : les pages sont des rangées de cartes
/// empilées tous les 0,5 à 5,7 unités en profondeur, et vues à 46 unités sous le champ de 75°
/// du jeu, celles de derrière glissaient de deux unités sous celles de devant — on lisait la
/// page précédente entre les lignes. À 230 unités sous le champ de [`vigor_field`], le glissement tombe
/// sous la demi-unité, que les jours entre les cartes cachent.
const VIGOR_EYE: [f32; 3] = [3.0, 230.0, 83.0];
///
/// C'est un plafond : dans une pièce, la caméra s'arrête devant ce qui est en face du testeur.
const VIGOR_HALF: f32 = 40.0;
/// La demi-hauteur cadrée au plan des cartes, [`VIGOR_HALF`] : les 71 unités de la machine et une
/// marge. À 230 unités, cela fait un champ de 20°.
fn vigor_field(distance: f32) -> f32 {
    2.0 * (VIGOR_HALF / distance).atan().to_degrees()
}

/// Le testeur de VIGUEUR ouvert : la machine, sa pose et ce que le joueur y règle.
pub(crate) struct VigorScreen {
    state: Vigor,
    machine: Machine,
    /// La pose locale où les séquences achevées ont laissé chaque nœud.
    pose: Vec<NifTransform>,
    /// Où la machine est posée dans le monde.
    origin: [f32; 3],
    /// D'où on la regarde, dans son repère.
    eye: [f32; 3],
    /// Les cartes fixes du meuble, escamotées, et la scène où elles l'ont été.
    tucked: (Vec<Tucked>, u64),
    /// Le regard d'avant, rendu à la fermeture : position, lacet et tangage en degrés, champ de
    /// vision.
    camera: ([f32; 3], f32, f32, f32),
    /// Ouvert par une quête, qui attend la fermeture pour reprendre.
    quest: bool,
}

/// Les choix de l'écran, sans le modèle ni sa caméra de présentation.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) enum CreationSave {
    Vigor { quest: bool, edit: vigor::Edit },
    Reflectron { quest: bool, edit: reflectron::Edit },
}

impl VigorScreen {
    /// Range la machine, remet les cartes du meuble et rend le champ de vision. Le regard d'avant
    /// revient à l'appelant : une partie qu'on recharge a déjà le sien.
    fn put_away(mut self, renderer: &mut Renderer) -> Machine {
        self.machine.hide(renderer);
        let (cards, epoch) = self.tucked;
        if epoch == renderer.scene_epoch() {
            renderer.untuck(cards);
        }
        renderer.set_field_of_view(self.camera.3);
        self.machine
    }
}

impl CreationSave {
    pub(crate) fn capture(
        vigor: Option<&VigorScreen>, mirror: Option<&Mirror>, esm: &esm::EsmContents,
    ) -> Option<Self> {
        if let Some(v) = vigor {
            return Some(Self::Vigor { quest: v.quest, edit: v.state.edit() });
        }
        mirror.map(|m| Self::Reflectron { quest: m.state.quest, edit: m.state.edit() })
    }

    pub(crate) fn resume(self, app: &mut App) {
        // En l'absence du modèle, même repli qu'à l'ouverture ordinaire :
        // la quête peut continuer avec la fiche inchangée.
        let (opened, quest, menu) = match self {
            Self::Vigor { quest, edit } => {
                let state = Vigor::resume(app.character.special, edit);
                (app.show_vigor(quest, state), quest, ScriptMenu::Special)
            }
            Self::Reflectron { quest, edit } => {
                (app.show_reflectron(quest, Some(edit)), quest, ScriptMenu::Race)
            }
        };
        if !opened && quest {
            app.scene.machine.menu_closed(menu);
        }
    }
}

/// Où une quête a envoyé un personnage.
pub(crate) struct Directed {
    pub(crate) package: u32,
    pub(crate) goal: [f32; 3],
    /// La référence visée par le paquet : le fauteuil où s'asseoir, le marqueur où attendre.
    pub(crate) target: u32,
    /// Le but est un meuble : il s'y assoit en arrivant.
    pub(crate) furniture: bool,
    /// Un paquet de dialogue : il engage la conversation quand celui à qui il parle est à portée.
    pub(crate) talk: bool,
    /// À qui il parle, et de quoi. Sans précision, au joueur, pour le saluer.
    pub(crate) address: Option<esm::Address>,
    /// Celui qu'il suit, ou qu'il vient trouver ; 0 pour personne.
    pub(crate) leader: u32,
    pub(crate) arrived: bool,
}

impl Directed {
    /// Il vient engager la conversation.
    pub(crate) fn will_talk(&self) -> bool {
        self.talk
    }

    /// Une quête l'a envoyé quelque part, et il n'y est pas encore.
    pub(crate) fn on_the_way(&self) -> bool {
        !self.arrived
    }
}

/// Un voisin réexamine ses paquets toutes les 150 ms : trois secondes pour les vingt d'un saloon.
const ROUTINE_EVERY: f32 = 0.15;
/// Jusqu'où, en unités : une cellule.
const ROUTINE_REACH: f32 = 4096.0;
/// Distance à laquelle un personnage est arrivé, en unités : une demi-largeur de lit.
const ARRIVED: f32 = 72.0;
/// Distance à laquelle un paquet de dialogue aborde le joueur : un peu plus de six mètres,
/// celle à laquelle Doc vous interpelle sur le pas de sa porte.
const ADDRESS: f32 = 450.0;
/// Hauteur du point du joueur que testent les volumes : le bassin plutôt que les pieds, qui
/// frôlent le bas d'un volume posé au ras du sol.
const PLAYER_CENTER: f32 = 40.0;
/// Portée à laquelle on adresse la parole à quelqu'un.
const TALK_REACH: f32 = 220.0;
/// Hauteur de la tête d'un personnage, que vise le réticule pour lui parler.
const HEAD: f32 = 110.0;
/// La demi-largeur de quelqu'un qu'on vise pour lui parler.
const SHOULDERS: f32 = 24.0;

/// La saisie et la reprise du brouillon partagent la limite du champ du jeu.
pub(crate) fn name_chars(text: &str, used: usize) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|c| !c.is_control()).take(24usize.saturating_sub(used))
}

impl App {
    /// Le menu de dialogue, la boîte de message ou la saisie du nom est ouvert : le jeu est en
    /// mode menu, les blocs `GameMode` s'arrêtent et les minuteries des quêtes avec eux.
    pub(crate) fn talk_menu_open(&self) -> bool {
        self.message_box.is_some()
            || self.menu.terminal.is_some()
            || self.menu.exchange.is_some()
            || self.menu.barter.is_some()
            || self.menu.bench.is_some()
            || self.menu.mending.is_some()
            || self.menu.wheel.is_some()
            || self.menu.rest.is_some()
            || self.menu.hack.is_some()
            || self.picking.is_some()
            || self.gambling.is_some()
            || self.name_entry.is_some()
            || self.vigor.is_some()
            || self.choice.is_some()
            || self.levelup.is_some()
            || self.mirror.is_some()
            || self.dialogue.as_ref().is_some_and(Dialogue::menu_open)
    }

    /// F9 peut arriver en plein choix. Ranger les modèles et rendre le champ
    /// de vision sans valider le personnage ni relancer les scripts du menu.
    pub(crate) fn cancel_creation(&mut self) {
        self.wake = None;
        self.choice = None;
        self.levelup = None;
        self.close_picking();
        self.leave_table();
        if let Some(mut mirror) = self.mirror.take() && let Some(r) = &mut self.renderer {
            mirror.parts.hide(r);
            r.set_field_of_view(mirror.camera.3);
            self.mirror_parts = Some(mirror.parts);
        }
        if let Some(screen) = self.vigor.take() {
            self.vigor_machine = match &mut self.renderer {
                Some(r) => Some(screen.put_away(r)),
                None => Some(screen.machine),
            };
        }
    }

    /// Ce que le HUD doit montrer de la parole : (sous-titre, dialogue, message, nom).
    pub(crate) fn talk_views(&self) -> (Option<String>, Option<DialogView>, Option<MessageView>, Option<String>) {
        let subtitle = self.dialogue.as_ref().and_then(|d| d.subtitle()).map(|(_, text)| text.to_string());
        let dialog = self.dialogue.as_ref().and_then(|d| d.current.as_ref()).filter(|c| c.menu).map(|c| DialogView {
            name: c.name.clone(),
            text: c.line.as_ref().map(|l| l.text.clone()),
            choices: c.choices.iter().map(|choice| choice.text.clone()).collect(),
            selected: c.selected,
        });
        let message = self.message_box.as_ref().map(|(_, view)| view.clone());
        (subtitle, dialog, message, self.name_entry.clone())
    }

    /// Applique ce que la machine demande de la parole et des personnages. Rend `false` pour un
    /// effet qui n'est pas de son ressort.
    pub(crate) fn apply_talk_effect(&mut self, effect: &Effect) -> bool {
        let headless = self.opts.screenshot.is_some();
        match *effect {
            // Un inconscient ne dit rien.
            Effect::Say { speaker, .. } | Effect::Converse { speaker, .. } if self.scene.machine.limp(speaker).is_some() => {}
            Effect::Say { speaker, topic, target } => {
                if let Some(dialogue) = self.dialogue.as_mut() {
                    dialogue.say(speaker, topic, target);
                }
            }
            Effect::Converse { speaker, target, topic } => {
                self.converse(speaker, target, topic);
            }
            Effect::Reconsider(actor) => self.reconsider(actor),
            Effect::Topic(topic) => {
                if let Some(dialogue) = self.dialogue.as_mut() {
                    dialogue.learn(topic);
                }
            }
            Effect::Ask { message, owner } => {
                let contents = &self.scene.contents;
                let Some(view) = MessageView::from_message(contents, message) else {
                    self.scene.machine.answer(owner, 0);
                    return true;
                };
                match headless {
                    // Une capture n'a personne pour répondre : le premier bouton.
                    true => self.scene.machine.answer(owner, 0),
                    false => {
                        self.message_box = Some((owner, view));
                        self.set_mouse_capture(false);
                    }
                }
            }
            Effect::Resume(form) => self.use_default(form),
            Effect::Trade(who) => self.trade_with(who),
            Effect::Open(menu) => self.open_menu(menu),
            Effect::Barter { merchant, favour } => self.open_barter(merchant, favour as f32),
            Effect::Gamble(table) => self.sit_at(table),
            Effect::Gesture { who, idle } => {
                if !self.act(who, idle, true) {
                    println!("[Geste] {who:08X} ne peut pas jouer {idle:08X} : hors de scène, ou séquence absente.");
                }
            }
            Effect::Gaze { who, at } => {
                if let Some(cast) = self.scene.cast_here() {
                    cast.look_at(who, at);
                }
            }
            Effect::PlayerPackage(package) => {
                if let (Some(wake), Some(vfs)) = (self.wake.as_mut(), self.vfs.as_ref()) {
                    wake.follow(package, &self.scene.contents, vfs);
                }
            }
            _ => return false,
        }
        true
    }

    /// Annonce un changement de karma : le message du jeu, son image et son bruit.
    pub(crate) fn announce_karma(&mut self, gained: bool, major: bool) {
        use crate::game::hud::Mood;
        let (setting, mood, fallback) = match (gained, major) {
            (true, false) => ("sKarmaMinorGained", Mood::KarmaUp, "Votre karma a augmenté !"),
            (true, true) => ("sKarmaMajorGained", Mood::KarmaHigh, "Votre karma a augmenté !"),
            (false, false) => ("sKarmaMinorLost", Mood::KarmaDown, "Votre karma a diminué !"),
            (false, true) => ("sKarmaMajorLost", Mood::KarmaLow, "Votre karma a diminué !"),
        };
        let text = self.text(setting, fallback);
        self.console.print(text.clone());
        self.script_notices.push_with(text, mood);
        self.audio.play_interface(if gained { "UIKarmaUp" } else { "UIKarmaDown" });
    }

    /// Annonce un changement de réputation. Un nouveau titre ouvre la boîte de message du jeu ; une
    /// simple hausse passe par un message en haut à gauche.
    pub(crate) fn announce_reputation(&mut self, form: u32, fame: bool, gained: bool, retitled: bool) {
        use crate::game::hud::Mood;
        let contents = self.scene.contents.clone();
        let Some(community) = contents.reputations.get(&form) else { return };
        let good = fame == gained;
        if !retitled {
            let (setting, fallback) = match (fame, gained) {
                (true, true) => ("sRepPositiveGain", "Bonne réputation accrue !"),
                (true, false) => ("sRepPositiveLoss", "Bonne réputation perdue"),
                (false, true) => ("sRepNegativeGain", "Mauvaise réputation accrue !"),
                (false, false) => ("sRepNegativeLoss", "Mauvaise réputation perdue"),
            };
            let text = format!("{} : {}", community.name, contents.text(setting, fallback));
            self.console.print(text.clone());
            return self.script_notices.push_with(text, if good { Mood::Happy } else { Mood::Sad });
        }
        let (fame, infamy) = self.scene.machine.standing(form);
        let (title, text) = crate::game::script::standing_title(&contents, (fame, infamy));
        let face = match fame.cmp(&infamy) {
            std::cmp::Ordering::Greater => "very_happy",
            std::cmp::Ordering::Less => "sad",
            std::cmp::Ordering::Equal => "neutral",
        };
        self.console.print(format!("{} : {title}.", community.name));
        self.audio.play_interface(if good { "UIRepGood" } else { "UIRepBad" });
        // Deux changements de suite auprès des mêmes gens : seul le dernier titre compte.
        self.announcements.retain(|view| view.title != community.name);
        self.announcements.push_back(MessageView {
            title: community.name.clone(),
            text: format!("{title}\n\n{text}"),
            buttons: vec![contents.text("sOK", "OK").to_owned()],
            icon: format!(r"Interface\Icons\Message Icons\glow_message_vaultboy_{face}.dds"),
            ..Default::default()
        });
    }

    /// Ouvre la prochaine annonce, quand rien d'autre n'occupe l'écran.
    pub(crate) fn tick_announcements(&mut self) {
        if !self.talk_menu_open()
            && let Some(view) = self.announcements.pop_front()
        {
            self.message_box = Some((0, view));
            self.pressed.clear();
            self.let_go();
            self.set_mouse_capture(false);
        }
    }

    /// Un écran de création du personnage : le nom, le visage, le S.P.E.C.I.A.L., les compétences
    /// marquées et les traits passent par les écrans du jeu. En capture, personne ne choisit :
    /// l'écran se referme aussitôt, ce qui laisse la quête reprendre exactement comme si le
    /// joueur l'avait validé sans rien changer.
    fn open_menu(&mut self, menu: ScriptMenu) {
        match menu {
            ScriptMenu::Name if self.opts.screenshot.is_none() => {
                self.name_entry = Some(self.character.name.clone());
                self.set_mouse_capture(false);
                return;
            }
            ScriptMenu::Race if self.opts.screenshot.is_none() && self.open_reflectron(true) => return,
            ScriptMenu::Special if self.opts.screenshot.is_none() && self.open_vigor(true, 0) => return,
            ScriptMenu::TagSkills if self.opts.screenshot.is_none() => return self.open_choice(Chooser::TagSkills, true),
            ScriptMenu::Traits if self.opts.screenshot.is_none() => return self.open_choice(Chooser::Traits, true),
            // Une capture n'a personne pour choisir : les suggestions du test, et aucun trait.
            ScriptMenu::TagSkills => {
                let suggested = self.suggested_tags().into_iter().map(|t| t as u32).collect();
                let options = (0..SKILLS.len() as u32).collect();
                let choice = Choice::new(Chooser::TagSkills, options, suggested, Vec::new(), true);
                return self.apply_choice(choice);
            }
            _ => {}
        }
        self.scene.machine.menu_closed(menu);
    }

    /// Le testeur et le visage ont leur propre caméra. Une sauvegarde doit garder le regard
    /// auquel on reviendra en refermant l'écran.
    pub(crate) fn creation_view(&self) -> Option<([f32; 3], f32, f32)> {
        let (eye, yaw, pitch, _) = self.vigor.as_ref().map(|v| v.camera)
            .or_else(|| self.mirror.as_ref().map(|m| m.camera))?;
        Some((eye, yaw, pitch))
    }

    // --- Le testeur de VIGUEUR ------------------------------------------------------------

    /// Ouvre le testeur sur la page donnée. Rend `false` si la machine est illisible : le menu
    /// se referme alors comme avant, et la quête continue.
    pub(crate) fn open_vigor(&mut self, quest: bool, page: usize) -> bool {
        let mut state = Vigor::new(self.character.special);
        state.page = page.min(vigor::PAGES - 1);
        self.show_vigor(quest, state)
    }

    /// Le testeur de la pièce où l'on est : sa position. La machine n'est jamais tournée (son seul
    /// exemplaire du jeu ne l'est pas), un meuble qui le serait ne peut donc pas la recevoir.
    fn vigor_cabinet(&self) -> Option<[f32; 3]> {
        let contents = &self.scene.contents;
        let room = contents.interiors.get(&self.scene.here)?;
        let found = room.references.iter().find(|r| {
            !self.hidden.contains(&r.form_id)
                && r.rotation.iter().all(|angle| angle.abs() < 0.01)
                && (r.scale - 1.0).abs() < 0.01
                && contents
                    .base_objects
                    .get(&r.base_id)
                    .is_some_and(|base| base.model.to_ascii_lowercase().contains(VIGOR_CABINET))
        })?;
        Some(found.position)
    }

    fn show_vigor(&mut self, quest: bool, state: Vigor) -> bool {
        if self.vigor.is_some() {
            return true;
        }
        let cabinet = self.vigor_cabinet();
        let Some(vfs) = self.vfs.clone() else { return false };
        let Some(renderer) = self.renderer.as_mut() else { return false };
        let settings = crate::render::world::game_settings(&vfs);
        let language = settings.get("General", "sLanguage");
        let mut machine = match self.vigor_machine.take() {
            Some(machine) => machine,
            None => match Machine::load(&vfs, VIGOR_TESTER, language) {
                Ok(machine) => machine,
                Err(e) => {
                    eprintln!("[VIGUEUR] {e}");
                    return false;
                }
            },
        };
        let camera = renderer.camera();
        let saved = (camera.position, camera.yaw.to_degrees(), camera.pitch.to_degrees(), camera.fovy.to_degrees());
        machine.set_lit(cabinet.is_some());
        let mut eye = VIGOR_EYE;
        let (origin, cards) = match cabinet {
            Some(origin) => {
                let mounted = self.scene.interiors.get(&self.scene.here);
                if let Some(mounted) = mounted {
                    let front = [origin[0] + eye[0], origin[1] + VIGOR_FRONT, origin[2] + eye[2]];
                    let reach = eye[1] - VIGOR_FRONT;
                    if let Some(wall) = mounted.collision.ray(front, [0.0, 1.0, 0.0], reach) {
                        eye[1] = VIGOR_FRONT + (wall - 8.0).max(30.0);
                    }
                }
                let location = mounted.map_or(0, |m| m.location);
                (origin, renderer.tuck(origin, location, painted_cards))
            }
            None => {
                let feet = self.player.feet;
                ([feet[0], feet[1], feet[2] - VIGOR_DEPTH], Vec::new())
            }
        };
        let tucked = (cards, renderer.scene_epoch());
        let mut pose = machine.rest();
        // Arriver directement sur une page : rejouer jusqu'au bout les séquences qui y mènent.
        for from in 0..state.page {
            if let Some(sequence) = machine.sequence(vigor::FORWARD[from]) {
                machine.play(&mut pose, sequence, machine.sequences[sequence].stop);
            }
        }
        renderer.set_field_of_view(vigor_field(eye[1]));
        println!("[VIGUEUR] Testeur ouvert, {} points à placer.", state.remaining());
        self.vigor = Some(VigorScreen { state, machine, pose, origin, eye, tucked, camera: saved, quest });
        self.audio.play_interface("uimenuok");
        self.set_mouse_capture(false);
        self.tick_vigor(0.0);
        true
    }

    /// Une image du testeur : la page qui tourne, les chiffres, la caméra.
    pub(crate) fn tick_vigor(&mut self, dt: f32) {
        let Some(screen) = self.vigor.as_mut() else { return };
        let Some(renderer) = self.renderer.as_mut() else { return };
        let Some(vfs) = self.vfs.clone() else { return };
        let machine = &screen.machine;
        let length = |name: &str| machine.sequence(name).map_or(0.0, |s| machine.sequences[s].duration());
        if let Some(done) = screen.state.advance(dt, length) {
            // La séquence achevée se pose pour de bon ; la suivante, s'il y en a une en file,
            // part de là.
            if let Some(sequence) = machine.sequence(done) {
                machine.play(&mut screen.pose, sequence, machine.sequences[sequence].stop);
            }
        }
        let mut pose = screen.pose.clone();
        if let Some(turn) = screen.state.turning {
            if let Some(sequence) = machine.sequence(turn.sequence) {
                machine.play(&mut pose, sequence, machine.sequences[sequence].start + turn.time);
            }
        }
        for (node, texture) in screen.state.textures() {
            screen.machine.set_texture(&node, &texture);
        }
        let shown = screen.machine.shown(&|_| false);
        screen.machine.show(renderer, &vfs, &pose, &shown, screen.origin, 0.0);
        let eye = std::array::from_fn(|a| screen.origin[a] + screen.eye[a]);
        renderer.set_camera_pose(eye, -90.0, 0.0);
    }

    /// Une touche, tant que le testeur est ouvert. Rend `true` s'il l'est.
    ///
    /// Les touches suivent les commandes de `love_tester_menu.xml`, transposées au clavier :
    /// gâchettes pour tourner les pages (ici Entrée et Retour arrière, ou Page suivante et
    /// précédente), croix gauche-droite pour la valeur, haut-bas pour choisir une ligne de la
    /// revue, et le bouton X pour sortir (Échap ou Tab).
    pub(crate) fn vigor_key(&mut self, code: KeyCode) -> bool {
        let Some(screen) = self.vigor.as_mut() else { return false };
        let input = match code {
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::PageDown | KeyCode::KeyE => {
                vigor::Input::Next
            }
            KeyCode::Backspace | KeyCode::PageUp | KeyCode::KeyQ => vigor::Input::Previous,
            KeyCode::ArrowRight | KeyCode::KeyD | KeyCode::NumpadAdd | KeyCode::Equal => vigor::Input::Increase,
            KeyCode::ArrowLeft | KeyCode::KeyA | KeyCode::NumpadSubtract | KeyCode::Minus => {
                vigor::Input::Decrease
            }
            KeyCode::ArrowUp | KeyCode::KeyW => vigor::Input::IndexUp,
            KeyCode::ArrowDown | KeyCode::KeyS => vigor::Input::IndexDown,
            KeyCode::Escape | KeyCode::Tab => vigor::Input::Done,
            KeyCode::F2 => {
                self.screenshot();
                return true;
            }
            _ => return true,
        };
        let outcome = screen.state.input(input);
        self.vigor_outcome(outcome);
        true
    }

    /// Le rayon part de la caméra du testeur. La machine n'est que translatée : les axes
    /// de la caméra valent aussi dans le repère où ses boutons sont animés.
    fn vigor_click(&mut self) {
        let Some(screen) = self.vigor.as_mut() else { return };
        let Some(renderer) = self.renderer.as_ref() else { return };
        let [w, h] = crate::render::ui::canvas_size(renderer.size.width, renderer.size.height);
        let camera = renderer.camera();
        let step = (camera.fovy * 0.5).tan() * 2.0 / h;
        let x = (self.cursor[0] - w * 0.5) * step;
        let y = (h * 0.5 - self.cursor[1]) * step;
        let forward = camera.forward();
        let (right, up) = camera.screen_axes();
        let ray = std::array::from_fn(|i| forward[i] + right[i] * x + up[i] * y);
        if let Some(name) = screen.machine.button(screen.eye, ray) {
            let outcome = screen.state.click(name);
            self.vigor_outcome(outcome);
        }
    }

    fn vigor_outcome(&mut self, outcome: vigor::Outcome) {
        let sound = match outcome {
            vigor::Outcome::Nothing => None,
            vigor::Outcome::Turned => Some("uimenuprevnext"),
            vigor::Outcome::Changed => Some("uimenufocus"),
            vigor::Outcome::Refused => Some("uimenucancel"),
            vigor::Outcome::Done => {
                self.close_vigor();
                return;
            }
        };
        if let Some(sound) = sound {
            self.audio.play_interface(sound);
        }
    }

    /// Valide le testeur : les valeurs passent au personnage et à la machine à scripts, le
    /// regard revient où il était, et la quête reprend.
    fn close_vigor(&mut self) {
        let Some(screen) = self.vigor.take() else { return };
        let tags = self.character.tags.clone();
        self.character = self.character.rebuilt(&self.game_data, screen.state.values, &tags);
        println!("[VIGUEUR] S.P.E.C.I.A.L. retenus : {:?}.", screen.state.values);
        let quest = screen.quest;
        self.vigor_machine = Some(match self.renderer.as_mut() {
            Some(renderer) => {
                let (position, yaw, pitch, _) = screen.camera;
                renderer.set_camera_pose(position, yaw, pitch);
                screen.put_away(renderer)
            }
            None => screen.machine,
        });
        self.audio.play_interface("uimenuok");
        self.sync_player_values();
        if quest {
            self.scene.machine.menu_closed(ScriptMenu::Special);
        }
        self.after_talk(true);
    }

    // --- Les compétences marquées et les traits -------------------------------------------

    /// Les trois compétences les mieux notées au test de Doc, par rang dans `SKILLS`.
    ///
    /// Chaque réponse du test incrémente une variable de `VCG01Test` nommée d'après une
    /// compétence (`nSneak`, `nMedicine`…). Le jeu ouvre ensuite l'écran avec les trois
    /// premières déjà marquées, et le joueur peut en changer.
    fn suggested_tags(&self) -> Vec<usize> {
        let Some(&test) = self.scene.contents.forms_by_name.get("vcg01test") else { return Vec::new() };
        // `nBigGuns` reste déclarée mais la compétence n'existe plus : on l'écarte.
        let mut scores: Vec<(f32, usize)> = self
            .scene
            .machine
            .quest_variables(test)
            .into_iter()
            // Un score nul n'est pas une suggestion : hors de la scène de Doc, le test n'a pas
            // été passé et toutes les variables valent 0.
            .filter(|&(_, value)| value > 0.0)
            .filter_map(|(name, value)| {
                let skill = name.strip_prefix('n')?;
                let code = actor_value_code(skill).filter(|&c| c != 33 && c >= 32)?;
                let rank = SKILLS.iter().position(|s| actor_value_code(s.editor_id) == Some(code))?;
                Some((value, rank))
            })
            .collect();
        // Tri stable : à égalité, l'ordre des variables du script décide, comme dans le jeu.
        scores.sort_by(|a, b| b.0.total_cmp(&a.0));
        scores.iter().take(chargen::TAGS).map(|&(_, rank)| rank).collect()
    }

    /// Les traits du plugin, jouables et visibles, dans l'ordre alphabétique de leur nom.
    fn trait_options(&self) -> Vec<u32> {
        let mut traits: Vec<(&str, u32)> = self
            .game_data
            .perks
            .iter()
            .filter(|(_, p)| p.is_trait && p.playable && !p.hidden && !p.name.is_empty())
            .map(|(&form, p)| (p.name.as_str(), form))
            .collect();
        traits.sort();
        traits.into_iter().map(|(_, form)| form).collect()
    }

    /// Ouvre l'écran des compétences marquées ou celui des traits.
    pub(crate) fn open_choice(&mut self, chooser: Chooser, quest: bool) {
        if self.choice.is_some() {
            return;
        }
        let choice = match chooser {
            Chooser::TagSkills => {
                let options = (0..SKILLS.len() as u32).collect();
                let mut suggested: Vec<u32> = self.suggested_tags().into_iter().map(|t| t as u32).collect();
                // Ouvert à la console, hors de la scène de Doc : ce qui est déjà marqué.
                if suggested.is_empty() {
                    suggested = self.character.tags.iter().map(|&t| t as u32).collect();
                }
                Choice::new(chooser, options, suggested.clone(), suggested, quest)
            }
            Chooser::Traits => {
                let options = self.trait_options();
                if options.is_empty() {
                    eprintln!("[Traits] Le plugin ne déclare aucun trait jouable.");
                }
                Choice::new(chooser, options, self.character.traits.clone(), Vec::new(), quest)
            }
        };
        self.choice = Some(choice);
        self.set_mouse_capture(false);
    }

    /// Ce que le joueur a choisi passe sur la fiche, avec ce qui en découle, et dans la machine
    /// à scripts.
    fn apply_choice(&mut self, choice: Choice) {
        match choice.chooser {
            Chooser::TagSkills => {
                let tags: Vec<usize> = choice.chosen.iter().map(|&t| t as usize).collect();
                let special = self.character.special;
                self.character = self.character.rebuilt(&self.game_data, special, &tags);
                let codes: Vec<u32> = tags.iter().filter_map(|&t| actor_value_code(SKILLS[t].editor_id)).collect();
                println!("[VCG01] Compétences marquées : {}.", tags.len());
                self.scene.machine.tag_skills(codes);
            }
            Chooser::Traits => {
                println!("[VCG01] Traits retenus : {}.", choice.chosen.len());
                self.character.traits = choice.chosen.clone();
            }
        }
        self.sync_player_values();
        if choice.quest {
            self.scene.machine.menu_closed(match choice.chooser {
                Chooser::TagSkills => ScriptMenu::TagSkills,
                Chooser::Traits => ScriptMenu::Traits,
            });
        }
    }

    /// Ce que l'écran montre, recalculé à chaque image.
    pub(crate) fn choice_view(&self) -> Option<(Chooser, ChoiceView)> {
        let choice = self.choice.as_ref()?;
        let esm = &self.game_data;
        let count = choice.chosen.len();
        let max = choice.chooser.max();
        let left = max - count.min(max);
        let view = match choice.chooser {
            Chooser::TagSkills => {
                let tags: Vec<usize> = choice.chosen.iter().map(|&t| t as usize).collect();
                let preview = self.character.rebuilt(esm, self.character.special, &tags);
                let rows = SKILLS
                    .iter()
                    .enumerate()
                    .map(|(i, skill)| {
                        let name = esm.actor_value(skill.editor_id, skill.fallback_name).to_string();
                        (name, Some(preview.skills[i]), tags.contains(&i))
                    })
                    .collect();
                let described = SKILLS.get(choice.cursor).and_then(|s| esm.actor_values.get(&s.editor_id.to_lowercase()));
                ChoiceView {
                    title: chargen::printf(esm.text("sSkillsTitle", "COMPÉTENCES MARQUÉES : %d/%d"), &[count, max]),
                    rows,
                    cursor: choice.cursor,
                    icon: described.map(|v| v.icon.clone()).unwrap_or_default(),
                    description: described.map(|v| v.description.clone()).unwrap_or_default(),
                    counter: match left {
                        0 => String::new(),
                        n => chargen::printf(esm.text("sSkillsCount", "Spécialiser %d compétence"), &[n]),
                    },
                    chosen: count,
                    max,
                }
            }
            Chooser::Traits => {
                let perk = |form: &u32| esm.perks.get(form);
                let rows = choice
                    .options
                    .iter()
                    .map(|form| (perk(form).map(|p| p.name.clone()).unwrap_or_default(), None, choice.chosen.contains(form)))
                    .collect();
                let described = choice.options.get(choice.cursor).and_then(perk);
                let title = match max {
                    1 => esm.text("sTraitMenuTitleTextSingular", "CHOISIR %d TRAIT"),
                    _ => esm.text("sTraitMenuTitleText", "CHOISIR JUSQU'À %d TRAIT(S)"),
                };
                let counter = match left {
                    1 => esm.text("sTraitMenuCounterSingular", "%d TRAIT RESTANT"),
                    _ => esm.text("sTraitMenuCounter", "%d TRAITS RESTANTS"),
                };
                ChoiceView {
                    title: chargen::printf(title, &[max]),
                    rows,
                    cursor: choice.cursor,
                    icon: described.map(|p| p.icon.clone()).unwrap_or_default(),
                    description: described.map(|p| p.description.clone()).unwrap_or_default(),
                    counter: chargen::printf(counter, &[left]),
                    chosen: count,
                    max,
                }
            }
        };
        Some((choice.chooser, view))
    }

    /// Une touche, tant qu'un écran de choix est ouvert. Rend `true` s'il l'est.
    ///
    /// Les touches du jeu sur PC : les flèches pour la liste, Entrée pour cocher, et les lettres
    /// que les fichiers affichent à côté des boutons — `R` pour « Rétablir » (`_PCButton_R`),
    /// `A` pour « OK » (`_PCButton_A`). Ce sont des touches physiques : `A` est le Q d'un
    /// clavier AZERTY, et c'est bien « Q) » que le jeu français affiche.
    pub(crate) fn choice_key(&mut self, code: KeyCode) -> bool {
        let Some(choice) = self.choice.as_mut() else { return false };
        match code {
            KeyCode::ArrowUp | KeyCode::KeyW => {
                choice.move_cursor(-1);
                self.audio.play_interface("uimenufocus");
            }
            KeyCode::ArrowDown | KeyCode::KeyS => {
                choice.move_cursor(1);
                self.audio.play_interface("uimenufocus");
            }
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyE => {
                let cursor = choice.cursor;
                self.choice_press(cursor);
            }
            KeyCode::KeyR => self.choice_press(chargen::RESET),
            KeyCode::KeyA | KeyCode::Tab => self.choice_press(chargen::DONE),
            KeyCode::F2 => self.screenshot(),
            _ => {}
        }
        true
    }

    /// Un geste sur l'écran : une ligne par son rang, ou l'un des deux boutons.
    fn choice_press(&mut self, what: usize) {
        let Some(choice) = self.choice.as_mut() else { return };
        let sound = match what {
            chargen::RESET => {
                choice.reset();
                "uimenuprevnext"
            }
            chargen::DONE if choice.complete() => {
                let Some(choice) = self.choice.take() else { return };
                self.audio.play_interface("uimenuok");
                self.apply_choice(choice);
                self.after_talk(true);
                return;
            }
            chargen::DONE => "uimenucancel",
            row => match choice.toggle(row) {
                true => "uimenuprevnext",
                false => "uimenucancel",
            },
        };
        self.audio.play_interface(sound);
    }

    /// Recopie la fiche du joueur dans la machine : `VCG01` lit ses S.P.E.C.I.A.L. pour choisir
    /// ce que Doc dira du testeur de VIGUEUR, le test psychologique pour pondérer les
    /// compétences, et les dialogues testent les traits par `HasPerk`.
    pub(crate) fn sync_player_values(&mut self) {
        let codes: Vec<(u32, usize, bool)> = SPECIAL
            .iter()
            .enumerate()
            .map(|(index, special)| (special.editor_id(), index, true))
            .chain(SKILLS.iter().enumerate().map(|(index, skill)| (skill.editor_id, index, false)))
            .filter_map(|(name, index, special)| Some((actor_value_code(name)?, index, special)))
            .collect();
        let machine = &mut self.scene.machine;
        for &(code, index, special) in &codes {
            let value = if special { self.character.special[index] } else { self.character.skills[index] };
            machine.set_permanent(code, f32::from(value));
        }
        machine.set_traits(self.character.traits.clone());
        // Puis ce que les effets en cours en font : c'est cela que `GetActorValue` rend.
        self.applied = machine.modifiers().clone();
        self.current = self.character.under(&self.game_data, &self.applied);
        for &(code, index, special) in &codes {
            let value = if special { self.current.special[index] } else { self.current.skills[index] };
            machine.set_actor_value(code, f32::from(value));
        }
        machine.sync_health(self.character.level, self.character.health, self.character.max_health);
        machine.sync_action_points(self.character.base_action_points(&self.game_data), self.character.action_points);
    }

    pub(crate) fn converse(&mut self, speaker: u32, target: u32, topic: u32) -> bool {
        self.break_up();
        let Some(vfs) = self.vfs.clone() else { return false };
        let Some(dialogue) = self.dialogue.as_mut() else { return false };
        let contents = self.scene.contents.clone();
        if !dialogue.converse(speaker, target, topic, &contents, &mut self.scene.machine, &vfs) {
            return false;
        }
        self.set_mouse_capture(false);
        true
    }

    /// Fait avancer la parole : phrase en cours, `SayTo` en attente, voix.
    pub(crate) fn tick_dialogue(&mut self, dt: f32) {
        let Some(vfs) = self.vfs.clone() else { return };
        let contents = self.scene.contents.clone();
        let was_open = self.talk_menu_open();
        if let Some(dialogue) = self.dialogue.as_mut() {
            dialogue.break_for_combat(&mut self.scene.machine);
            dialogue.update(dt, &contents, &mut self.scene.machine, &vfs);
            // Une capture n'a personne pour choisir : la première réponse, tant que la scène du
            // réveil se joue. Une conversation ouverte à la console reste affichée.
            if self.opts.screenshot.is_some() && self.wake.is_some() {
                dialogue.choose(&contents, &mut self.scene.machine, &vfs);
            }
        }
        self.play_cue();
        self.after_talk(was_open);
        self.face_speaker(dt);
    }

    /// Celui qui parle au joueur s'arrête et se tourne vers lui, et la vue vers celui-là, comme dans le
    /// jeu : quand c'est lui qui vient, il arrive souvent de côté ou de dos. Sans le premier, Sunny
    /// accueillait le joueur de profil, les yeux sur le mur. Un « Salut. » lancé en passant ne fait ni l'un ni
    /// l'autre : il volait la vue du joueur à chaque habitant croisé.
    fn face_speaker(&mut self, dt: f32) {
        /// Par seconde : le regard est posé en une demi-seconde.
        const TURN: f32 = 7.0;
        let player = self.scene.machine.player_form();
        let current = self.dialogue.as_ref().filter(|d| d.aside().is_none()).and_then(|d| d.current.as_ref());
        let Some(speaker) = current.filter(|c| c.menu && c.target == player).map(|c| c.speaker) else { return };
        if self.wake.is_some() {
            return;
        }
        let feet = self.player.feet;
        if let Some(cast) = self.scene.cast_here() {
            cast.meet(speaker, player, feet, false);
        }
        if self.player.mode != crate::Mode::FirstPerson {
            return;
        }
        let Some((_, at)) = self.residents().into_iter().find(|&(r, _)| r == speaker) else { return };
        let Some(renderer) = self.renderer.as_mut() else { return };
        let camera = renderer.camera();
        let (eye, yaw, pitch) = (camera.position, camera.yaw, camera.pitch);
        let to = [at[0] - eye[0], at[1] - eye[1], at[2] + HEAD * 0.9 - eye[2]];
        let flat = to[0].hypot(to[1]);
        if flat < 1.0 {
            return;
        }
        let share = 1.0 - (-TURN * dt).exp();
        let turn = (to[1].atan2(to[0]) - yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        let tilt = to[2].atan2(flat) - pitch;
        renderer.set_camera_pose(eye, (yaw + turn * share).to_degrees(), (pitch + tilt * share).to_degrees());
    }

    /// Lance ou coupe la voix que le dialogue demande.
    fn play_cue(&mut self) {
        let Some(cue) = self.dialogue.as_mut().and_then(|d| d.cue.take()) else { return };
        if let Some(id) = self.voice.take() {
            self.audio.stop_voice(id);
        }
        if let Cue::Play(Some(clip)) = cue {
            let from = self.dialogue.as_ref().and_then(|d| d.from_afar()).and_then(|speaker| self.position_of(speaker));
            self.voice = match from {
                Some([x, y, z]) => self.audio.play_voice_at(clip, [x, y, z + HEAD]),
                None => self.audio.play_clip(clip, crate::audio::mixer::Bus::Speech),
            };
        }
    }

    /// Après un geste dans la parole : ce que les scripts des répliques ont demandé, et la
    /// souris rendue au regard si le dernier menu s'est refermé.
    pub(crate) fn after_talk(&mut self, was_open: bool) {
        self.play_cue();
        self.apply_script_effects();
        if was_open && !self.talk_menu_open() && self.wake.is_none() {
            self.set_mouse_capture(true);
        }
    }

    /// Une touche, tant que la parole tient le jeu. Rend `true` si elle a servi.
    pub(crate) fn talk_key(&mut self, code: KeyCode) -> bool {
        if self.exchange_key(code) || self.wheel_key(code) || self.rest_key(code) || self.barter_key(code) || self.bench_key(code) || self.mending_key(code) || self.picking_key(code) || self.gambling_key(code) || self.hacking_key(code) {
            return true;
        }
        if let Some(reader) = &mut self.menu.terminal {
            let stay = match code {
                KeyCode::ArrowUp | KeyCode::ArrowLeft | KeyCode::PageUp | KeyCode::KeyW => {
                    reader.step(-1);
                    true
                }
                KeyCode::ArrowDown | KeyCode::ArrowRight | KeyCode::PageDown | KeyCode::KeyS => {
                    reader.step(1);
                    true
                }
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyE => {
                    reader.confirm(&self.scene.contents, &mut self.scene.machine)
                }
                KeyCode::Tab | KeyCode::Escape | KeyCode::Backspace => {
                    reader.back(&self.scene.contents, &mut self.scene.machine)
                }
                KeyCode::F2 => { self.screenshot(); true }
                _ => true,
            };
            self.menu.clear_talk_hits();
            if !stay {
                self.menu.terminal = None;
                self.pressed.clear();
                self.set_mouse_capture(true);
            }
            // Une entrée a pu ouvrir une porte ou faire sonner une alarme.
            self.apply_script_effects();
            return true;
        }
        let was_open = self.talk_menu_open();
        if let Some((owner, view)) = self.message_box.as_mut() {
            match code {
                KeyCode::PageUp | KeyCode::ArrowLeft => view.page = view.page.saturating_sub(1),
                KeyCode::PageDown | KeyCode::ArrowRight => {
                    view.page = (view.page + 1).min(self.menu.message_pages() - 1);
                }
                KeyCode::ArrowUp | KeyCode::KeyW => view.selected = view.selected.saturating_sub(1),
                KeyCode::ArrowDown | KeyCode::KeyS => {
                    view.selected = (view.selected + 1).min(view.buttons.len().saturating_sub(1))
                }
                KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyE => {
                    let (owner, index) = (*owner, view.selected);
                    self.answer_box(owner, index);
                }
                KeyCode::F2 => self.screenshot(),
                _ => {}
            }
            return true;
        }
        let Some(vfs) = self.vfs.clone() else { return false };
        let contents = self.scene.contents.clone();
        let Some(dialogue) = self.dialogue.as_mut() else { return false };
        let menu = dialogue.menu_open();
        let speaking = dialogue.current.as_ref().is_some_and(|c| c.line.is_some());
        match code {
            KeyCode::ArrowUp | KeyCode::KeyW if menu => dialogue.select(-1),
            KeyCode::ArrowDown | KeyCode::KeyS if menu => dialogue.select(1),
            // Passer une phrase : dans le menu comme dans le jeu, et en sous-titre tant que le
            // joueur est cloué au lit — sinon Espace est le saut. Pas avant qu'il se soit redressé :
            // le réveil se joue en entier.
            KeyCode::Space | KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::KeyE
                if speaking && (menu || self.wake.as_ref().is_some_and(|wake| wake.is_awake())) =>
            {
                dialogue.skip(&contents, &mut self.scene.machine, &vfs)
            }
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space | KeyCode::KeyE if menu => {
                dialogue.choose(&contents, &mut self.scene.machine, &vfs)
            }
            KeyCode::Tab | KeyCode::Escape if menu => dialogue.leave(&mut self.scene.machine),
            KeyCode::F2 if menu => self.screenshot(),
            _ => return menu,
        }
        self.after_talk(was_open);
        true
    }

    fn answer_box(&mut self, owner: u32, index: usize) {
        self.message_box = None;
        self.audio.play_interface("uimenuok");
        // Les annonces du moteur n'ont pas de script qui attende une réponse.
        if owner != 0 {
            self.scene.machine.answer(owner, index);
        }
        self.after_talk(true);
    }

    /// Un clic sur un menu de la parole ou pour passer une phrase au réveil.
    pub(crate) fn talk_click(&mut self) -> bool {
        if self.level_click() || self.wheel_click() || self.rest_click() || self.exchange_click() || self.barter_click() || self.bench_click() || self.mending_click() || self.picking_click() || self.gambling_click() || self.hacking_click() {
            return true;
        }
        if self.menu.terminal.is_some() {
            if let Some(i) = self.menu.talk_at(self.cursor)
                && let Some(reader) = &mut self.menu.terminal
            {
                reader.hover(i);
                self.talk_key(KeyCode::Enter);
            }
            return true;
        }
        if self.mirror.is_some() {
            if let Some(hit) = self.menu.talk_at(self.cursor) {
                self.reflectron_press(hit);
            }
            return true;
        }
        if self.vigor.is_some() {
            self.vigor_click();
            return true;
        }
        if self.choice.is_some() {
            if let Some(hit) = self.menu.talk_at(self.cursor) {
                self.choice_press(hit);
            }
            return true;
        }
        if self.name_entry.is_some() {
            if self.menu.name_ok_at(self.cursor) {
                self.name_key(KeyCode::Enter, None, false);
            }
            return true;
        }
        if !self.talk_menu_open() {
            // Au lit, les SayTo se disent en sous-titre, sans ouvrir de menu.
            // Debout, le clic reste à l'arme, même si quelqu'un parle.
            return self.wake.is_some() && self.talk_key(KeyCode::Space);
        }
        let hit = self.menu.talk_at(self.cursor);
        if let Some((owner, _)) = self.message_box.as_ref() {
            if let Some(index) = hit {
                let owner = *owner;
                self.answer_box(owner, index);
            }
            return true;
        }
        let Some(vfs) = self.vfs.clone() else { return true };
        let contents = self.scene.contents.clone();
        if let Some(dialogue) = self.dialogue.as_mut() {
            let speaking = dialogue.current.as_ref().is_some_and(|c| c.line.is_some());
            match (speaking, hit) {
                (true, _) => dialogue.skip(&contents, &mut self.scene.machine, &vfs),
                (false, Some(index)) => {
                    dialogue.hover(index);
                    dialogue.choose(&contents, &mut self.scene.machine, &vfs);
                }
                (false, None) => return true,
            }
        }
        self.after_talk(true);
        true
    }

    pub(crate) fn talk_hover(&mut self) {
        if self.mirror.is_some() {
            return self.reflectron_hover();
        }
        if self.wheel_hover() || self.vigor.is_some() || self.level_hover() || self.picking_hover() || self.gambling_hover() || self.hacking_hover() || self.mending_hover() {
            return;
        }
        let Some(index) = self.menu.talk_at(self.cursor) else { return };
        if let Some(exchange) = &mut self.menu.exchange {
            exchange.hover(index);
            return;
        }
        if let Some(barter) = &mut self.menu.barter {
            barter.hover(index);
            return;
        }
        if let Some(bench) = &mut self.menu.bench {
            bench.hover(index);
            return;
        }
        if let Some(reader) = &mut self.menu.terminal {
            reader.hover(index);
            return;
        }
        if let Some(choice) = self.choice.as_mut() {
            if index < choice.options.len() {
                choice.cursor = index;
            }
            return;
        }
        if let Some((_, view)) = self.message_box.as_mut() {
            view.selected = index;
        } else if let Some(dialogue) = self.dialogue.as_mut() {
            dialogue.hover(index);
        }
    }

    /// La saisie du nom (`GetPlayerName`).
    pub(crate) fn name_key(&mut self, code: KeyCode, text: Option<&str>, repeat: bool) {
        let Some(name) = self.name_entry.as_mut() else { return };
        match code {
            KeyCode::Enter | KeyCode::NumpadEnter if !repeat => {
                let chosen = name.trim().to_owned();
                if !chosen.is_empty() {
                    self.character.name = chosen;
                }
                self.name_entry = None;
                self.audio.play_interface("uimenuok");
                self.scene.machine.menu_closed(ScriptMenu::Name);
                self.after_talk(true);
            }
            KeyCode::Backspace => {
                name.pop();
            }
            KeyCode::F2 if !repeat => self.screenshot(),
            KeyCode::F5 if !repeat => self.quick_save(),
            KeyCode::F9 if !repeat => self.quick_load(),
            _ => name.extend(name_chars(text.unwrap_or(""), name.chars().count())),
        }
    }

    // --- Les personnages ------------------------------------------------------------------

    /// Où se trouve une référence de la pièce : un habitant là où il marche, sinon là où
    /// l'éditeur l'a posée.
    pub(crate) fn position_of(&self, form: u32) -> Option<[f32; 3]> {
        if let Some(position) = self.residents().into_iter().find(|&(r, _)| r == form).map(|(_, p)| p) {
            return Some(position);
        }
        let placed = self.scene.contents.interiors.get(&self.scene.here).and_then(|room| {
            room.references.iter().chain(&room.actors).find(|r| r.form_id == form).map(|r| r.position)
        });
        // Dehors, un but est un repère que les paquets visent : la machine sait où il est.
        placed.or_else(|| {
            let at = self.scene.machine.whereabouts(form)?;
            (at.place == self.scene.here).then_some(at.position)
        })
    }

    /// Les habitants animés de la pièce, par référence.
    pub(crate) fn residents(&self) -> Vec<(u32, [f32; 3])> {
        self.scene.cast_seen().map(|c| c.residents()).unwrap_or_default()
    }

    /// Réévalue les paquets d'un personnage, comme `EVP` : le premier dont les conditions
    /// tiennent l'emporte.
    ///
    /// Seuls les personnages dont un paquet porte des conditions sont concernés : les autres
    /// suivent leur emploi du temps, que ce module ne touche pas. Doc Mitchell en a sept, de
    /// « reste à son chevet » (étape 40) à « attend le joueur à la porte » (étape 115).
    pub(crate) fn reconsider(&mut self, actor: u32) {
        // Ceux d'ailleurs attendront qu'on entre chez eux : leurs paquets ne mènent nulle part
        // qu'on puisse voir, et leurs positions sont dans un autre repère.
        match self.residents().iter().any(|&(r, _)| r == actor) {
            true => self.reconsider_resident(actor),
            false => self.summon(actor),
        }
    }

    /// Le parcours collectif connaît déjà les présents. Refaire cette liste pour
    /// chacun d'eux rendrait chaque changement d'étape quadratique.
    fn reconsider_resident(&mut self, actor: u32) {
        self.choose_package(actor, true);
    }

    /// `anew` : un moment qui justifie un nouveau tirage. Entre deux, celui dont une condition est
    /// un tirage au sort (`GetRandomPercent`) garde ce qu'il a tiré, sans quoi il changerait d'avis
    /// toutes les trois secondes.
    fn choose_package(&mut self, actor: u32, anew: bool) {
        const RANDOM_PERCENT: u16 = 77;
        if self.scene.machine.is_dead(actor) || self.obey(actor) {
            return;
        }
        let contents = self.scene.contents.clone();
        let base = self.scene.machine.base_of(actor);
        // Sans modèle, ses paquets sont déjà complets. Inutile de copier le visage
        // et l'inventaire de chaque habitant pour décider où il va.
        let Some(actor_data) = contents.actors.get(&base) else { return };
        let inherited = if actor_data.template == 0 { None } else { contents.resolved_actor(base) };
        let npc = inherited.as_ref().unwrap_or(actor_data);
        let mut conditions = npc.packages.iter().filter_map(|p| contents.package_conditions.get(p)).peekable();
        if conditions.peek().is_none() || !anew && conditions.flatten().any(|c| c.function == RANDOM_PERCENT) {
            return;
        }
        let player = self.scene.machine.player_form();
        let hour = self.scene.sky.hour();
        let chosen = npc.packages.iter().copied().find(|p| {
            contents.packages.get(p).is_some_and(|pack| pack.on_duty(hour))
                && contents.package_conditions.get(p).is_none_or(|c| self.scene.machine.holds(c, actor, player))
        });
        let Some(chosen) = chosen else { return };
        if self.directed.get(&actor).is_some_and(|d| d.package == chosen) {
            return;
        }
        let pack = contents.packages[&chosen];
        let target = match pack.place {
            esm::Place::Reference(form) => form,
            _ => 0,
        };
        let goal = match pack.place {
            esm::Place::Reference(form) => self.position_of(form),
            esm::Place::Mark => contents
                .interiors
                .get(&self.scene.here)
                .and_then(|room| room.actors.iter().find(|r| r.form_id == actor))
                .map(|r| r.position),
            _ => None,
        };
        let furniture = self.base_kind(target) == Some(*b"FURN");
        // Aller quelque part, c'est une consigne. Vaquer, patrouiller, manger ou dormir, c'est une
        // occupation, que le chargement a déjà traduite. Vaquer autour d'un meuble, comme Doc dans
        // son fauteuil, revient à s'y asseoir.
        let moving = match pack.kind {
            package::TRAVEL | package::DIALOGUE | package::USE_ITEM_AT | package::GUARD | package::FIND => true,
            package::SANDBOX => furniture,
            _ => false,
        };
        let goal = goal.filter(|_| moving);
        if goal.is_some() {
            println!("[IA] 0x{actor:08X} suit le paquet 0x{chosen:08X} ({}).", pack.kind_str());
        }

        // À la reprise, la consigne peut encore viser le siège qu'il occupe.
        let seat = self.scene.machine.furniture_of(actor);
        let seated = seat != 0 && furniture && target == seat;
        if seat != 0 && !seated {
            self.scene.machine.sit(actor, 0);
        }
        self.scene.machine.set_package(actor, chosen);
        if let Some(cast) = self.scene.cast_here() {
            match goal {
                Some(_) => cast.direct(actor, goal),
                None => cast.follow_package(actor, chosen),
            };
        }
        let talk = self.should_greet(actor, chosen, pack.kind);
        self.directed.insert(actor, Directed {
            package: chosen,
            goal: goal.unwrap_or([f32::NAN; 3]),
            target,
            furniture,
            talk,
            address: pack.address,
            // Un garde suit son officier, un compagnon suit le joueur.
            leader: pack.leader,
            arrived: seated || goal.is_none(),
        });
    }

    /// L'envoie à une porte, comme le ferait un paquet de voyage.
    pub(crate) fn send(&mut self, actor: u32, package: u32, goal: [f32; 3]) {
        self.scene.machine.set_package(actor, package);
        if let Some(cast) = self.scene.cast_here() {
            cast.direct(actor, Some(goal));
        }
        self.directed.insert(actor, Directed {
            package, goal, target: 0, furniture: false, talk: false, address: None, leader: 0, arrived: false,
        });
    }

    /// Reconstituer la même consigne ne doit pas rouvrir le dialogue en
    /// sortant du menu. Une autre consigne met fin à cette salutation.
    pub(crate) fn should_greet(&mut self, actor: u32, chosen: u32, kind: u8) -> bool {
        if self.greeted.get(&actor) == Some(&chosen) {
            return false;
        }
        self.greeted.remove(&actor);
        kind == package::DIALOGUE
    }

    /// Tous les habitants de la pièce réévaluent leurs paquets : une étape de quête vient de
    /// changer ce que leurs conditions lisent.
    pub(crate) fn reconsider_all(&mut self) {
        self.scene.refresh_packages = false;
        for (actor, _) in self.residents() {
            self.reconsider_resident(actor);
        }
        // Ceux que leur seul horaire mène : `GetIsCurrentPackage` les lit aussi.
        let followed: Vec<_> = self.scene.cast_here().map(|cast| cast.packages().collect()).unwrap_or_default();
        for (actor, package) in followed {
            self.scene.machine.set_package(actor, package);
        }
    }

    /// Entre deux coups de sonnette de l'horloge, les voisins du joueur se reposent la question à
    /// tour de rôle : 103 conditions de paquets mesurent une distance, qu'aucune étape de quête
    /// n'annonce.
    pub(crate) fn tick_routines(&mut self, dt: f32) {
        self.routine_wait -= dt;
        if self.routine_wait > 0.0 || self.wake.is_some() || self.talk_menu_open() {
            return;
        }
        self.routine_wait = ROUTINE_EVERY;
        self.tick_followers();
        let feet = self.player.feet;
        let mut near = self.residents();
        near.retain(|(_, at)| (at[0] - feet[0]).hypot(at[1] - feet[1]) <= ROUTINE_REACH);
        if near.is_empty() {
            return;
        }
        self.routine_turn = (self.routine_turn + 1) % near.len();
        let actor = near[self.routine_turn].0;
        // Au combat, on ne pense pas à dîner.
        if self.scene.machine.can_act(actor) && self.scene.machine.combat_target(actor).is_none() {
            self.choose_package(actor, false);
        }
    }

    pub(crate) fn base_kind(&self, form: u32) -> Option<[u8; 4]> {
        self.scene.contents.base_objects.get(&self.scene.machine.base_of(form)).map(|b| b.kind)
    }

    /// Les personnages arrivés : s'asseoir, ou aborder celui à qui leur paquet les envoie parler.
    pub(crate) fn arrivals(&mut self, player: [f32; 3]) {
        self.handle_arrivals(player, &self.residents());
    }

    fn handle_arrivals(&mut self, player: [f32; 3], residents: &[(u32, [f32; 3])]) {
        let player_form = self.scene.machine.player_form();
        let mut talk = Vec::new();
        let mut reached = Vec::new();
        let mut halted = Vec::new();
        for (&actor, directed) in self.directed.iter_mut() {
            // Le paquet peut précéder la perte de connaissance. Garder la
            // consigne en attente jusqu'au réveil, salutation comprise. Et jusqu'à la fin du
            // combat : on ne vient pas faire la conversation en se battant.
            let taken = !self.scene.machine.can_act(actor) || self.scene.machine.combat_target(actor).is_some();
            if (directed.arrived && !directed.talk) || taken {
                continue;
            }
            let Some(&(_, position)) = residents.iter().find(|(r, _)| *r == actor) else { continue };
            if !directed.arrived {
                let d = (position[0] - directed.goal[0]).hypot(position[1] - directed.goal[1]);
                if d > ARRIVED {
                    continue;
                }
                directed.arrived = true;
                if !directed.talk {
                    reached.push((actor, directed.package));
                }
                if directed.furniture {
                    self.scene.machine.sit(actor, directed.target);
                }
            }
            if directed.talk {
                let esm::Address { to, topic } = directed.address.unwrap_or(esm::Address { to: player_form, topic: 0 });
                // Absent d'ici, on ne lui parle pas : les survivants de Nipton visent quelqu'un du 188.
                let at = match to == player_form {
                    true => Some(player),
                    // Ni hors de portée d'oreille : la zone chargée couvre tout le désert, et l'on entendrait
                    // le 188 depuis Primm.
                    false => residents
                        .iter()
                        .find(|(r, _)| *r == to)
                        .map(|&(_, at)| at)
                        .filter(|_| (position[0] - player[0]).hypot(position[1] - player[1]) < crate::chatter::EARSHOT),
                };
                // Celui qui vient le trouver finit d'abord son chemin.
                let near = if directed.leader != 0 && !directed.goal[0].is_nan() { crate::orders::HEEL + 50.0 } else { ADDRESS };
                if at.is_some_and(|at| (position[0] - at[0]).hypot(position[1] - at[1]) < near) {
                    directed.talk = false;
                    if directed.leader != 0 {
                        (directed.leader, directed.goal) = (0, [f32::NAN; 3]);
                        halted.push(actor);
                    }
                    talk.push((actor, directed.package, to, topic));
                }
            }
        }
        // Il est venu, il parle : il ne marche plus.
        if let Some(cast) = self.scene.cast_here() {
            halted.into_iter().for_each(|actor| _ = cast.direct(actor, None));
        }
        // Arrivé : c'est ce qu'attendent les blocs `OnPackageDone`, et un ordre s'arrête là. Il reprendra sa
        // journée à son prochain tour, quelques secondes plus tard.
        for (actor, package) in reached {
            self.scene.machine.fulfil(actor, package);
        }
        for (actor, package, to, topic) in talk {
            let spoke = self.greeted.get(&actor) != Some(&package);
            if to != player_form {
                // Entre eux, sans menu : le joueur n'a rien à répondre.
                if let Some(dialogue) = self.dialogue.as_mut() {
                    dialogue.say(actor, topic, to);
                }
                self.greeted.insert(actor, package);
            } else if self.converse(actor, to, topic) {
                self.greeted.insert(actor, package);
            }
            if spoke && self.greeted.get(&actor) == Some(&package) {
                self.scene.machine.fulfil(actor, package);
            }
        }
    }

    /// Les volumes de déclenchement, contre le joueur et les habitants.
    pub(crate) fn test_triggers(&mut self, player: [f32; 3]) {
        let mut occupants = vec![(
            self.scene.machine.player_form(),
            [player[0], player[1], player[2] + PLAYER_CENTER],
        )];
        occupants.extend(self.residents().into_iter().map(|(r, p)| (r, [p[0], p[1], p[2] + PLAYER_CENTER])));
        self.scene.machine.triggers(&occupants);
    }

    /// Le personnage que vise le réticule, s'il est plus proche que l'objet visé.
    pub(crate) fn aim_resident(&mut self, eye: [f32; 3], forward: [f32; 3]) {
        // Ni à travers un mur, ni derrière ce qu'on vise déjà.
        let wall = self.scene.solid().ray_surface(eye, forward, TALK_REACH, self.scene.relief()).map_or(TALK_REACH, |hit| hit.0 + 20.0);
        let limit = self.aimed.as_ref().map_or(TALK_REACH, |t| t.distance).min(wall);
        let mut best: Option<(f32, u32, ResidentAction)> = None;
        let residents = self.residents();
        self.aim_hostile(eye, forward, &residents);
        // Personne n'est à portée de voix si ses pieds sont à plus d'une portée et d'une taille.
        let far = (limit + HEAD + 45.0).powi(2);
        for (reference, position) in residents {
            if (0..3).map(|a| (position[a] - eye[a]).powi(2)).sum::<f32>() > far {
                continue;
            }
            if self.hidden.contains(&reference) || !self.scene.machine.is_present(reference) {
                continue;
            }
            // Un corps est à terre, et se fouille.
            let dead = self.scene.machine.is_dead(reference);
            let lying = self.scene.cast_here().is_some_and(|cast| cast.is_asleep(reference));
            // Debout, on le vise des pieds à la tête et sur sa largeur d'épaules ; couché, là où il est.
            let (height, girth) = match dead || self.scene.machine.is_down(reference) {
                true => (12.0, 45.0),
                false if lying => (HEAD * 0.4, 45.0),
                false => {
                    let flat = (position[0] - eye[0]).hypot(position[1] - eye[1]);
                    let run = forward[0].hypot(forward[1]).max(1e-3);
                    ((eye[2] + forward[2] / run * flat - position[2]).clamp(10.0, HEAD), SHOULDERS)
                }
            };
            let center = [position[0], position[1], position[2] + height];
            let to: [f32; 3] = std::array::from_fn(|a| center[a] - eye[a]);
            let along: f32 = (0..3).map(|a| to[a] * forward[a]).sum();
            if along <= 0.0 || along > limit {
                continue;
            }
            let off: f32 = (0..3).map(|a| (to[a] - forward[a] * along).powi(2)).sum::<f32>().sqrt();
            if off < girth && best.is_none_or(|(d, ..)| along < d)
                && let Some(action) = match dead {
                    true => Some(ResidentAction::Search),
                    false if self.scene.machine.pocket_of(reference) != Pocket::Closed => Some(ResidentAction::Pickpocket),
                    false => resident_action(&self.scene.machine, reference),
                }
            {
                best = Some((along, reference, action));
            }
        }
        let Some((distance, reference, action)) = best else { return };
        let contents = &self.scene.contents;
        let base = self.scene.machine.base_of(reference);
        let name = contents.names.get(&base).cloned().unwrap_or_default();
        let verb = match action {
            ResidentAction::Talk => contents.text("sTalk", "Parler"),
            ResidentAction::Activate => contents.text("sActivate", "Activer"),
            ResidentAction::Search => contents.text("sSearch", "Fouiller"),
            ResidentAction::Pickpocket => contents.text("sPickpocket", "Faire les poches"),
        }.to_string();
        self.aimed = Some(crate::Target {
            form: reference,
            prompt: format!("{verb} {name}"),
            verb,
            name,
            count: 1,
            item: 0,
            distance,
            crime: false,
        });
    }

    /// E sur quelqu'un : il salue.
    pub(crate) fn talk_to(&mut self, reference: u32) -> bool {
        if !self.scene.machine.can_act(reference)
            || !self.residents().iter().any(|&(r, _)| r == reference)
            || resident_action(&self.scene.machine, reference) != Some(ResidentAction::Talk)
        {
            return false;
        }
        let player = self.scene.machine.player_form();
        if let Some(cast) = self.scene.cast_here() {
            cast.wake(reference);
        }
        self.converse(reference, player, 0);
        self.apply_script_effects();
        true
    }

    /// E sur un meuble : le joueur s'y assoit, ce que lisent `IsCurrentFurnitureRef` et le
    /// déclencheur du canapé de Doc.
    pub(crate) fn sit_on(&mut self, form: u32, position: [f32; 3]) {
        let player = self.scene.machine.player_form();
        self.scene.machine.sit(player, form);
        self.seated = Some((form, position));
        self.player.feet = position;
        self.player.vertical_speed = 0.0;
        self.last_feet = position;
        if self.player.mode == crate::Mode::FirstPerson && let Some(r) = &mut self.renderer {
            r.set_camera_position(self.player.seated_eye(&self.scene.movement));
        }
    }

    pub(crate) fn stand_up(&mut self) {
        if self.seated.take().is_some() {
            let player = self.scene.machine.player_form();
            self.scene.machine.sit(player, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_incapacitated_resident_waits_to_speak_or_sit() {
        let mut app = App::new(crate::Options::default());
        let mut data = esm::EsmContents::default();
        let stats = esm::ActorStats { base_health: 50, endurance: 1, level: 1, ..Default::default() };
        data.actors.insert(20, esm::Actor { stats: Some(stats), ..Default::default() });
        let here = [0.; 3];
        let residents = [(101, here), (102, here), (103, here), (104, here)];
        for &(who, _) in &residents {
            data.bases.insert(who, 20);
            let chair = who == 102;
            app.directed.insert(who, Directed {
                package: 70, goal: here, target: 45, furniture: chair, talk: !chair, address: None, leader: 0, arrived: !chair,
            });
        }
        app.scene.machine = crate::game::script::Machine::load(&data);
        app.scene.machine.set_unconscious(101, true);
        app.scene.machine.set_unconscious(102, true);
        app.scene.machine.knock_out(103);
        app.handle_arrivals(here, &residents);
        assert!(app.directed[&101].talk && app.directed[&103].talk);
        assert!(!app.directed[&104].talk);
        assert!(!app.directed[&102].arrived);
        assert_eq!(app.scene.machine.furniture_of(102), 0);

        app.scene.machine.set_unconscious(101, false);
        app.scene.machine.set_unconscious(102, false);
        app.handle_arrivals(here, &residents);
        assert!(!app.directed[&101].talk && app.directed[&103].talk);
        assert_eq!(app.scene.machine.furniture_of(102), 45);
    }

    #[test]
    fn a_word_to_a_neighbour_waits_for_the_player_to_be_in_earshot() {
        let mut app = App::new(crate::Options::default());
        let mut data = esm::EsmContents::default();
        let stats = esm::ActorStats { base_health: 50, endurance: 1, level: 1, ..Default::default() };
        data.actors.insert(20, esm::Actor { stats: Some(stats), ..Default::default() });
        data.bases.insert(101, 20);
        let here = [0.; 3];
        app.scene.machine = crate::game::script::Machine::load(&data);
        app.directed.insert(101, Directed {
            package: 70, goal: here, target: 0, furniture: false, talk: true,
            address: Some(esm::Address { to: 101, topic: 5 }), leader: 0, arrived: true,
        });
        app.handle_arrivals([36_000.0, 0.0, 0.0], &[(101, here)]);
        assert!(app.directed[&101].talk);
        // Ni en plein combat.
        app.scene.machine.start_combat(101, app.scene.machine.player_form());
        app.handle_arrivals([600.0, 0.0, 0.0], &[(101, here)]);
        assert!(app.directed[&101].talk);
        app.scene.machine.stop_combat(101);
        app.handle_arrivals([600.0, 0.0, 0.0], &[(101, here)]);
        assert!(!app.directed[&101].talk);
    }

    #[test]
    fn a_greeting_belongs_to_one_actor_and_one_order() {
        let mut app = App::new(crate::Options::default());
        assert!(app.should_greet(1, 70, package::DIALOGUE));
        // Avoir reçu la consigne ne signifie pas avoir parlé.
        assert!(app.should_greet(1, 70, package::DIALOGUE));
        app.greeted.insert(1, 70);
        assert!(!app.should_greet(1, 70, package::DIALOGUE));
        assert!(app.should_greet(2, 70, package::DIALOGUE));
        assert!(!app.should_greet(1, 80, package::TRAVEL));
        assert!(app.should_greet(1, 70, package::DIALOGUE));
        app.greeted.insert(1, 70);
        assert!(app.should_greet(1, 71, package::DIALOGUE));
    }
}
