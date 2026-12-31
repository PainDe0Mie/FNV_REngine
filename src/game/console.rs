//! La console de commandes, ouverte par la touche `²`.
//!
//! C'est celle du jeu d'origine, à la même place et sur la même touche : un bandeau noir sur la
//! moitié basse de l'écran, un journal qui défile, une invite. Elle sert à ce à quoi sert une
//! console — se poser où l'on veut, changer l'heure, régler un effet, sans avoir à relancer le
//! moteur avec d'autres options en ligne de commande.
//!
//! # Où s'arrête ce module
//!
//! Il ne fait que deux choses : tenir l'état de la saisie, et **traduire une ligne en
//! [`Cmd`]**. Il n'exécute rien — ni la caméra, ni le ciel, ni le rendu ne lui sont accessibles.
//! C'est ce qui permet de tester l'analyse de toutes les commandes sans ouvrir de fenêtre ni de
//! GPU, et c'est `main` qui décide ensuite quoi en faire.

use crate::render::effects::Effect;
use crate::render::ui::{Align, Color, DrawList, FontId, Rect};

use super::menu::Palette;
use super::player::Mode;
use super::sky::SkyMode;

/// Lignes de journal conservées. Au-delà, les plus anciennes s'effacent.
const MAX_LINES: usize = 240;

/// Hauteur d'une ligne dans le cadre virtuel de 960 de haut.
const LINE_HEIGHT: f32 = 24.0;

/// Part de la hauteur de l'écran qu'occupe le bandeau.
const PANEL_SHARE: f32 = 0.45;

/// Marge intérieure du bandeau.
const PADDING: f32 = 18.0;

/// Ce qu'une ligne saisie demande au jeu.
///
/// L'énumération est volontairement fermée : une commande inconnue n'arrive jamais jusqu'ici,
/// elle est refusée à l'analyse avec un message qui dit quoi taper.
// `Copy` a sauté quand une commande s'est mise à porter un nom : une quête se désigne par son
// identifiant d'éditeur, qui est du texte.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// Lister les commandes.
    Aide,
    /// Marcher, ou voler.
    GameMode(Mode),
    /// Se poser à une position du monde.
    Teleport([f32; 3]),
    /// Dire où l'on est.
    Ou,
    /// Ce qui joue, et pourquoi.
    Musique,
    /// Tuer un habitant, par son numéro.
    Tuer(u32),
    /// `demembrer <numéro> <membre> [eclate]` : 0 le tronc, 1 la tête, 3 et 5 les bras, 7 et 10 les jambes.
    Demembrer(u32, u8, bool),
    /// `troc <numéro>` : ouvre la boutique d'un marchand.
    Troc(u32),
    /// `inconscient <numéro>` : lui fait perdre conscience, ou la lui rend.
    Inconscient(u32),
    /// Envoyer quelqu'un à pied à un endroit du lieu où il se trouve.
    Aller(u32, [f32; 3]),
    /// `assommer <numéro>` : le met à terre quelques secondes.
    Assommer(u32),
    /// `enable <numéro>` et `disable <numéro>` : faire venir ou disparaître une référence, comme
    /// le font les scripts des quêtes.
    Montrer(u32, bool),
    /// Fixer une compétence, par un morceau de son nom interne.
    Competence(usize, u8),
    /// `sethardcore 0` ou `1`.
    Hardcore(bool),
    /// Lire ou régler l'état d'un membre du joueur, ses radiations ou un besoin, comme dans un script.
    Membre(u32, Option<f32>),
    /// Tenir une touche enfoncée un moment, comme au clavier.
    Touche(winit::keyboard::KeyCode, f32),
    /// La même, qui reste enfoncée : de quoi faire marcher le joueur pendant un plan filmé.
    Tenir(winit::keyboard::KeyCode),
    /// Poser la souris, en parts de l'écran.
    Souris(f32, f32),
    /// Le bouton gauche, là où est la souris, dans un écran ouvert.
    Clic,
    /// Se poser devant une référence, par son numéro.
    Devant(u32),
    /// Face au visage de quelqu'un : sa référence, la distance, et l'angle autour de lui en degrés.
    Portrait(u32, f32, f32),
    /// Tourner le regard : lacet et tangage, en degrés.
    Regard(f32, f32),
    /// Activer ce qui est sous le réticule, comme la touche E.
    ///
    /// Avec `tp` et `regard`, c'est ce qui permet de rejouer un geste au chiffre près — et donc
    /// de vérifier en capture ce qu'un ramassage ou une porte font vraiment.
    Activer,
    /// S'accroupir ou se relever, comme la touche du jeu.
    Accroupi,
    /// Régler l'heure de jeu.
    Heure(f32),
    /// Force de l'occlusion ambiante.
    Occlusion(f32),
    /// Montrer l'occlusion seule, en niveaux de gris.
    OcclusionVue(bool),
    /// Éclairage par les cartes de normales des matériaux.
    Normales(bool),
    /// Reflets des cartes d’environnement des matériaux.
    Reflets(bool),
    /// Réponse propre à chaque matière : rugosité, métal, Fresnel.
    Matieres(bool),
    /// Les ombres que portent les lampes d'une pièce.
    OmbresLampes(bool),
    /// Les intérieurs chargés avec le dehors, vus par les vitres et rejoints par la porte ouverte, comme dans
    /// les options d'affichage.
    Interieurs(bool),
    /// Tourner la tête : le lacet et l'inclinaison, en degrés.
    Regarder(f32, f32),
    /// L'étalonnage du jeu, comme dans les options d'affichage.
    Teinte(bool),
    /// L'exposition qui suit ce qu'on regarde ; sans choix, dit où elle en est.
    Adaptation(Option<bool>),
    /// Les animations améliorées, ou celles du jeu telles quelles.
    Aisance(bool),
    /// L'émotion que prennent les visages, et sa force.
    Humeur(Option<(u32, f32)>),
    /// L'un des réglages des animations améliorées : son nom et sa valeur, de 0 à 3.
    Ampleur(String, u8),
    Herbe(u8),
    /// L'anticrénelage temporel, comme dans les options d'affichage.
    Lissage(bool),
    /// Méthode d'agrandissement (0, 1 ou 3) et échelle de la scène en pour cent.
    Fsr(u8, Option<u32>),
    Rebonds(bool),
    Rayons(bool),
    /// Lancer de rayons : 0 rien, 1 ombres, 2 reflets, 3 lumière indirecte.
    LancerDeRayons(u8),
    /// Les nuages en volume et leur ombre.
    Nuages(bool),
    /// Les creux des surfaces.
    Relief(bool),
    /// `tm` : montrer ou cacher l'interface, comme dans le jeu.
    ToggleMenus,
    /// Qualité de diffusion cutanée, du mode désactivé à Ultra.
    Peau(u8),
    Ciel(SkyMode),
    /// Aperçu devant la caméra à un âge donné en millisecondes.
    Effet(Effect, u16),
    /// `placeatme <base> [combien] [distance]` : faire venir quelqu'un, ou une explosion, devant soi.
    Appeler(String, u32, f32),
    Yeux(bool),
    Pupilles(Option<u8>),
    /// Aperçu du taux de perfusion, sans modifier la santé.
    Sang(Option<u8>),
    Models(Option<u8>),
    /// `memoire` : ce qui occupe la mémoire de la carte, du plus lourd au plus léger.
    Memoire,
    /// Taille des textures, de 0 (512) à 3 (4K).
    Textures(Option<u32>),
    /// Finesse des ombres portées, en texels par cascade. `0` les éteint.
    Ombres(u32),
    /// Correction de luminosité, en multiple de l'exposition que l'heure commande.
    Expo(f32),
    /// Force du bloom. `0` l'éteint.
    Bloom(f32),
    /// Force du vent, en multiple de celle que la météo commande. `0` fige la végétation.
    Vent(f32),
    /// Élimination hors champ : `None` bascule.
    Culling(Option<bool>),
    /// Enregistrer une capture d'écran.
    Capture,
    /// Interroger une quête, ou la faire avancer d'une étape.
    ///
    /// C'est la seule façon d'atteindre une quête sans la jouer, et donc de vérifier que la
    /// machine à scripts fait ce qu'elle prétend.
    Quete(String, Option<u16>),
    /// Ce que la machine à scripts fait tourner, et ce qui lui manque.
    Scripts,
    /// Entrer dans une cellule close par son nom d'éditeur, ou en ressortir sans argument.
    ///
    /// Le pendant de `quete` pour les lieux : atteindre le sous-sol de la REPCONN en jouant
    /// demanderait de traverser la moitié de la carte, et on n'aurait vérifié que le trajet.
    Cellule(Option<String>),
    /// Mettre des objets dans le sac du joueur, par nom d'éditeur ou par FormID en hexadécimal.
    ///
    /// Un nombre négatif en retire. C'est la commande du jeu d'origine, `player.additem`, et elle
    /// sert à la même chose : remplir le Pip-Boy pour le regarder, sans traverser la carte.
    AjouterObjet(String, i32),
    /// `equipitem <arme>` : la mettre en main ; sans argument, ranger celle qu'on tient.
    Equiper(Option<String>),
    /// Un coup de détente, comme un clic gauche.
    Tirer,
    /// Porter l'arme à l'œil, comme en tenant le clic droit, ou la baisser.
    Viser,
    /// Un coup puissant au corps à corps, comme le clic gauche tenu.
    Puissant(crate::brawl::Lunge),
    /// `attendre <secondes>` : laisser passer le temps de jeu, image par image. Entre deux
    /// `--commande`, c'est ce qui laisse l'arme se réarmer et un mort tomber.
    Attendre(f32),
    /// `xp <n>` : gagner de l'expérience, et monter de niveau s'il y a de quoi.
    Experience(i32),
    /// `karma <n>` : ce qu'un acte ajoute au karma, ou lui retire.
    Karma(i32),
    /// `renommee <REPU> <n>` et `infamie <REPU> <n>` : la réputation auprès d'une communauté.
    Renommee { community: String, fame: bool, by: f32 },
    /// `utiliser <objet>` : prendre un remède, de la nourriture ou un livre, donné au besoin.
    Utiliser(String),
    /// `aptitude <EDID>` : recevoir un degré d'une aptitude, sans condition.
    Aptitude(String),
    /// `pv <n>` : les points de vie du joueur, bornés à son maximum. À zéro, il meurt.
    Pv(f32),
    /// `playgroup <groupe>` : faire jouer un groupe d'animation (`forward`, `fastleft`…) à tous les
    /// habitants de la scène, sur place ; seul, les rendre à leur allure.
    JouerGroupe(Option<String>),
    /// Passer de la vue subjective à la troisième personne, et inversement (touche F).
    /// L'angle optionnel fait tourner la caméra autour du joueur, en degrés : `vue 90` le montre de
    /// profil, pour regarder une pose.
    Vue(Option<f32>),
    /// Engager la conversation avec quelqu'un, par le nom d'éditeur de sa référence : ce que
    /// fait `StartConversation`, sans attendre que la quête le demande.
    Parler(String, Option<String>),
    /// `aparte <numéro> <numéro>` : envoyer le premier habitant parler au second, sans attendre qu'il
    /// en ait envie.
    Aparte(u32, u32),
    /// `postes` : qui se tient à un repère dans ce lieu, et lequel.
    Postes,
    /// Regarde chaque objet du lieu et compte ceux que le réticule trouve.
    Reticule,
    /// Ouvrir le testeur de VIGUEUR, sur une page donnée : 0 l'accueil, 1 à 7 les attributs,
    /// 8 la revue. Ce que fait `ShowLoveTesterMenu`, sans attendre Doc Mitchell.
    Vigueur(usize),
    /// S'asseoir à une table d'un casino, puis y jouer ces touches.
    Casino(super::script::gambling::Game, String, String),
    /// Ouvrir l'écran des compétences marquées, ce que fait `ShowTagSkillsMenu` chez Doc.
    Competences,
    /// Ouvrir l'écran des traits, ce que fait `ShowTraitMenu` chez Doc.
    Traits,
    /// Ouvrir le Reflectron, ce que fait `ShowRaceMenu` chez Doc, puis y choisir des lignes dans
    /// l'ordre : `reflectron 0 2` ouvre l'ethnie et prend la troisième. `retour` revient aux
    /// catégories.
    Reflectron(Vec<usize>),
    /// `script <ligne>` : exécuter une ligne de script du jeu, `SunnyREF.EquipItem ArmorLeather`.
    Script(String),
    /// Vider le journal.
    Effacer,
    Quitter,
}

/// Analyse une ligne saisie.
///
/// La barre oblique est facultative — on la tape par habitude, mais dans une console qui
/// n'accueille que des commandes elle ne distingue rien. La casse ne compte pas, et chaque verbe
/// répond à son nom français comme à son nom anglais : le jeu d'origine ne connaît que les
/// seconds, et les garder évite d'avoir à réapprendre ce qu'on sait déjà.
pub fn parse(line: &str) -> Result<Cmd, String> {
    let line = line.trim().trim_start_matches('/');
    let mut words = line.split_whitespace();
    let Some(verb) = words.next() else {
        return Err("Ligne vide.".into());
    };
    // `player.additem` : le jeu d'origine préfixe ses commandes de la référence qui les subit.
    // Le joueur est ici le seul sujet possible, donc le préfixe ne dit rien de plus.
    let verb = verb
        .split_once('.')
        .filter(|(subject, _)| subject.eq_ignore_ascii_case("player"))
        .map_or(verb, |(_, verb)| verb);
    let args: Vec<&str> = words.collect();

    // Un nombre attendu à telle place, avec un message qui nomme la commande fautive.
    let number = |index: usize, what: &str| -> Result<f32, String> {
        let raw = args.get(index).ok_or_else(|| format!("Il manque {what}."))?;
        raw.replace(',', ".")
            .parse::<f32>()
            .map_err(|_| format!("'{raw}' n'est pas un nombre ({what})."))
    };

    match verb.to_lowercase().as_str() {
        "aide" | "help" | "?" => Ok(Cmd::Aide),

        "gamemode" | "mode" => match args.first().map(|a| a.to_lowercase()) {
            Some(a) if matches!(a.as_str(), "1" | "joueur" | "pied" | "marche") => {
                Ok(Cmd::GameMode(Mode::FirstPerson))
            }
            Some(a) if matches!(a.as_str(), "2" | "vol" | "god" | "libre") => {
                Ok(Cmd::GameMode(Mode::God))
            }
            Some(a) => Err(format!("Mode '{a}' inconnu. 1 = à pied, 2 = vol libre.")),
            None => Err("gamemode 1 (à pied) ou gamemode 2 (vol libre).".into()),
        },

        "tp" | "teleport" => Ok(Cmd::Teleport([
            number(0, "la coordonnée X")?,
            number(1, "la coordonnée Y")?,
            number(2, "l'altitude Z")?,
        ])),

        "aller" | "goto" => {
            let form = args.first().and_then(|raw| u32::from_str_radix(raw.trim_start_matches("0x"), 16).ok());
            let form = form.ok_or("aller <numéro hexadécimal d'un habitant> <x> <y> <z>.")?;
            Ok(Cmd::Aller(form, [number(1, "la coordonnée X")?, number(2, "la coordonnée Y")?, number(3, "l'altitude Z")?]))
        }

        "devant" | "moveto" | "portrait" | "tuer" | "kill" | "troc" | "inconscient" | "assommer" | "enable" | "disable" => {
            let raw = args.first().ok_or("devant, portrait, tuer, enable ou disable <numéro hexadécimal d'une référence>.")?;
            let digits = raw.trim_start_matches("0x");
            let form = u32::from_str_radix(digits, 16).map_err(|_| format!("'{raw}' n'est pas un numéro."))?;
            Ok(match verb.to_lowercase().as_str() {
                "tuer" | "kill" => Cmd::Tuer(form),
                "troc" => Cmd::Troc(form),
                "inconscient" => Cmd::Inconscient(form),
                "assommer" => Cmd::Assommer(form),
                "enable" => Cmd::Montrer(form, true),
                "disable" => Cmd::Montrer(form, false),
                "portrait" => {
                    let or = |rank: usize, what, default| if args.len() > rank { number(rank, what) } else { Ok(default) };
                    Cmd::Portrait(form, or(1, "la distance", 45.0)?.clamp(10.0, 500.0), or(2, "l'angle", 0.0)?)
                }
                _ => Cmd::Devant(form),
            })
        }

        "demembrer" | "démembrer" => {
            let form = args.first().and_then(|raw| u32::from_str_radix(raw.trim_start_matches("0x"), 16).ok());
            let kind = args.get(1).and_then(|raw| raw.parse::<u8>().ok()).filter(|&kind| kind <= 13);
            let (Some(form), Some(kind)) = (form, kind) else {
                return Err("demembrer <numéro hexadécimal> <membre> [eclate] : 1 la tête, 3 et 5 les bras, 7 et 10 les jambes, 0 le tronc.".into());
            };
            Ok(Cmd::Demembrer(form, kind, args.len() > 2))
        }

        "sethardcore" => Ok(Cmd::Hardcore(number(0, "0 ou 1")? != 0.0)),

        "setav" | "getav" => {
            let wanted = args.first().ok_or("getav <membre> ou setav <membre ou compétence> <valeur>.")?;
            let read = verb.eq_ignore_ascii_case("getav");
            if let Some(code @ (25..=31 | 54 | 73..=75)) = super::script::actor_value_code(wanted) {
                if read {
                    return Ok(Cmd::Membre(code, None));
                }
                let value = number(1, "la santé du membre")?;
                if !value.is_finite() {
                    return Err("La santé d'un membre doit être un nombre fini.".into());
                }
                return Ok(Cmd::Membre(code, Some(value.clamp(0., if code > 31 { 1000. } else { 100. }))));
            }
            if read {
                return Err("getav <membre>, par exemple getav LeftMobilityCondition.".into());
            }
            let name = format!("av{}", wanted.to_lowercase());
            let rank = super::character::SKILLS
                .iter()
                .position(|s| s.editor_id.to_lowercase().starts_with(&name))
                .ok_or_else(|| format!("Aucune compétence ne s'appelle '{wanted}'."))?;
            Ok(Cmd::Competence(rank, number(1, "la valeur")?.clamp(0.0, 100.0) as u8))
        }

        "vats" | "svav" => Ok(Cmd::Touche(winit::keyboard::KeyCode::KeyV, 0.)),
        "touche" | "tapkey" | "tenir" => {
            use winit::keyboard::KeyCode::*;
            let name = args.first().ok_or("touche <nom> [secondes], par exemple touche e.")?.to_lowercase();
            let (_, code) = [
                ("e", KeyE), ("f", KeyF), ("q", KeyA), ("a", KeyA), ("z", KeyW), ("w", KeyW), ("s", KeyS), ("d", KeyD),
                ("haut", ArrowUp), ("bas", ArrowDown), ("gauche", ArrowLeft), ("droite", ArrowRight),
                ("0", Digit0), ("1", Digit1), ("2", Digit2), ("3", Digit3), ("4", Digit4),
                ("5", Digit5), ("6", Digit6), ("7", Digit7), ("8", Digit8), ("9", Digit9),
                ("entree", Enter), ("espace", Space), ("tab", Tab), ("echap", Escape),
                ("suppr", Delete), ("f5", F5), ("f9", F9), ("r", KeyR), ("t", KeyT), ("v", KeyV), ("x", KeyX), ("ctrl", ControlLeft), ("verrmaj", CapsLock),
            ]
            .into_iter()
            .find(|(known, _)| *known == name)
            .ok_or_else(|| format!("Touche inconnue : '{name}'."))?;
            if verb.eq_ignore_ascii_case("tenir") {
                return Ok(Cmd::Tenir(code));
            }
            let time = if args.len() > 1 { number(1, "la durée")?.clamp(0.0, 60.0) } else { 0.0 };
            Ok(Cmd::Touche(code, time))
        }

        "souris" | "mouse" => Ok(Cmd::Souris(number(0, "la part de largeur")?, number(1, "la part de hauteur")?)),

        "clic" | "click" => Ok(Cmd::Clic),
        "musique" | "music" => Ok(Cmd::Musique),
        "ou" | "où" | "pos" | "where" => Ok(Cmd::Ou),

        "regard" | "look" => Ok(Cmd::Regard(number(0, "le lacet")?, number(1, "le tangage")?)),

        "activer" | "activate" => Ok(Cmd::Activer),
        "accroupi" | "sneak" => Ok(Cmd::Accroupi),

        "quete" | "quête" | "quest" => {
            let name = args
                .first()
                .ok_or("quete <nom> pour l'état, quete <nom> <étape> pour l'y amener.")?;
            let stage = match args.get(1) {
                None => None,
                Some(raw) => Some(
                    raw.parse::<u16>()
                        .map_err(|_| format!("'{raw}' n'est pas un numéro d'étape."))?,
                ),
            };
            Ok(Cmd::Quete(name.to_string(), stage))
        }

        "scripts" => Ok(Cmd::Scripts),

        "competences" | "compétences" | "tagskills" | "showtagskillsmenu" => Ok(Cmd::Competences),
        "traits" | "showtraitmenu" => Ok(Cmd::Traits),
        "reflectron" | "showracemenu" => args
            .iter()
            .map(|raw| match raw.to_lowercase().as_str() {
                "retour" | "back" => Ok(crate::game::reflectron::BACK),
                "suite" | "next" => Ok(crate::game::reflectron::NEXT),
                other => other.parse::<usize>().map_err(|_| format!("reflectron : ligne invalide '{raw}'")),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Cmd::Reflectron),

        "casino" => {
            use super::script::gambling::Game;
            let game = match args.first().map(|raw| raw.to_lowercase()).as_deref() {
                Some("blackjack") => Game::Blackjack,
                Some("machine") => Game::Slots,
                Some("roulette") => Game::Roulette,
                _ => return Err("casino blackjack|machine|roulette [casino] [touches]".to_string()),
            };
            let word = |rank: usize, usual: &str| args.get(rank).map_or(usual, |raw| raw).to_string();
            Ok(Cmd::Casino(game, word(1, "thetops"), word(2, "")))
        }

        "vigueur" | "special" | "showlovetestermenu" => match args.first() {
            None => Ok(Cmd::Vigueur(0)),
            Some(raw) => match raw.parse::<usize>() {
                Ok(page) if page <= 8 => Ok(Cmd::Vigueur(page)),
                _ => Err(format!("'{raw}' : la page va de 0 (accueil) à 8 (revue).")),
            },
        },

        "parler" | "talk" | "startconversation" => {
            let name = args.first().ok_or("parler <référence> [sujet], par exemple parler DocMitchellREF.")?;
            Ok(Cmd::Parler(name.to_string(), args.get(1).map(|t| t.to_string())))
        }

        "aparte" | "aparté" => {
            let form = |rank: usize| {
                let raw = args.get(rank).ok_or("aparte <numéro> <numéro> : deux références d'habitants.")?;
                u32::from_str_radix(raw.trim_start_matches("0x"), 16).map_err(|_| format!("'{raw}' n'est pas un numéro."))
            };
            Ok(Cmd::Aparte(form(0)?, form(1)?))
        }

        "postes" => Ok(Cmd::Postes),
        "reticule" => Ok(Cmd::Reticule),

        "cellule" | "cell" => Ok(Cmd::Cellule(args.first().map(|n| n.to_string()))),

        "additem" | "objet" | "donner" => {
            let name = args.first().ok_or("additem <objet> [nombre], par nom ou par FormID.")?;
            let count = match args.get(1) {
                None => 1,
                Some(raw) => raw
                    .parse::<i32>()
                    .map_err(|_| format!("'{raw}' n'est pas un nombre entier d'objets."))?,
            };
            Ok(Cmd::AjouterObjet(name.to_string(), count))
        }

        "equipitem" | "equiper" | "equip" => Ok(Cmd::Equiper(args.first().map(|n| n.to_string()))),
        "tirer" | "fire" => Ok(Cmd::Tirer),
        "viser" | "aim" => Ok(Cmd::Viser),
        "puissant" | "power" => {
            use crate::brawl::Lunge;
            match args.first().copied().unwrap_or_default().to_lowercase().as_str() {
                "" => Ok(Cmd::Puissant(Lunge::Standing)),
                "avant" => Ok(Cmd::Puissant(Lunge::Forward)),
                "arriere" | "arrière" => Ok(Cmd::Puissant(Lunge::Back)),
                "gauche" => Ok(Cmd::Puissant(Lunge::Left)),
                "droite" => Ok(Cmd::Puissant(Lunge::Right)),
                other => Err(format!("puissant [avant|arriere|gauche|droite], et non '{other}'.")),
            }
        }
        "attendre" | "wait" => Ok(Cmd::Attendre(number(0, "la durée")?.clamp(0.0, 60.0))),
        "xp" | "rewardxp" => Ok(Cmd::Experience(number(0, "l'expérience")?.clamp(0.0, 1e6) as i32)),
        "karma" | "rewardkarma" => Ok(Cmd::Karma(number(0, "le karma")?.clamp(-2000.0, 2000.0) as i32)),
        "renommee" | "renommée" | "infamie" => {
            let community = args.first().ok_or("renommee ou infamie <REPU> <n>, par exemple infamie RepNVNCR 20.")?;
            Ok(Cmd::Renommee { community: community.to_string(), fame: verb.to_lowercase() != "infamie", by: number(1, "la valeur")? })
        }
        "utiliser" | "use" => args.first().map(|n| Cmd::Utiliser(n.to_string())).ok_or("utiliser <EDID>".into()),
        "aptitude" | "addperk" => args.first().map(|n| Cmd::Aptitude(n.to_string())).ok_or("aptitude <EDID>".into()),
        "pv" | "hp" => Ok(Cmd::Pv(number(0, "les points de vie")?.max(0.0))),
        "playgroup" | "animer" => Ok(Cmd::JouerGroupe(args.first().map(|n| n.to_string()))),
        "vue" | "pov" => match args.first() {
            None => Ok(Cmd::Vue(None)),
            Some(angle) => angle.parse().map(|a| Cmd::Vue(Some(a))).map_err(|_| "vue [angle en degrés]".to_string()),
        },

        "heure" | "time" => {
            let hour = number(0, "l'heure")?;
            match (0.0..=24.0).contains(&hour) {
                true => Ok(Cmd::Heure(hour)),
                false => Err(format!("L'heure va de 0 à 24, pas {hour}.")),
            }
        }

        "ao" | "occlusion" => match args.first().map(|a| a.to_lowercase()) {
            Some(a) if a == "vue" || a == "debug" => Ok(Cmd::OcclusionVue(true)),
            Some(a) if a == "image" || a == "normal" => Ok(Cmd::OcclusionVue(false)),
            Some(_) => {
                let force = number(0, "la force")?;
                match (0.0..=4.0).contains(&force) {
                    true => Ok(Cmd::Occlusion(force)),
                    false => Err(format!("La force va de 0 à 4, pas {force}.")),
                }
            }
            None => Err("ao <0 à 4>, ao vue (occlusion seule), ao image.".into()),
        },

        "script" => match line.split_once(char::is_whitespace) {
            Some((_, code)) => Ok(Cmd::Script(code.trim().to_string())),
            None => Err("script <ligne>, par exemple script SunnyREF.EquipItem ArmorLeather.".into()),
        },
        "placeatme" | "appeler" => {
            let name = args.first().ok_or("placeatme <base> [combien] [distance], par nom ou par FormID.")?;
            let count = args.get(1).map_or(Ok(1), |n| n.parse()).map_err(|_| "Nombre attendu.")?;
            let distance = args.get(2).map_or(Ok(200.0), |n| n.parse()).map_err(|_| "Distance attendue.")?;
            Ok(Cmd::Appeler(name.to_string(), count, distance))
        }
        "effet" => {
            let (kind, ms) = match args.as_slice() {
                [kind] => (kind, 0),
                [kind, age] => (kind, age.parse::<u16>().map_err(|_| "Âge attendu en millisecondes.")?),
                _ => return Err("Utilisez effet <matière> [ms], par exemple effet métal 80.".into()),
            };
            let effect: Effect = kind.parse()?;
            if ms >= effect.duration_ms() {
                return Err(format!("Cet effet est terminé à {} ms.", effect.duration_ms()));
            }
            Ok(Cmd::Effet(effect, ms))
        }
        "ciel" => match args.as_slice() {
            [mode] => mode.parse().map(Cmd::Ciel),
            _ => Err("Utilisez ciel original ou ciel atmosphere.".into()),
        },

        "yeux" => match args.as_slice() {
            [v] if v.eq_ignore_ascii_case("on") => Ok(Cmd::Yeux(true)),
            [v] if v.eq_ignore_ascii_case("off") => Ok(Cmd::Yeux(false)),
            _ => Err("Utilisez yeux on ou yeux off.".into()),
        },

        "pupilles" => match args.as_slice() {
            [v] if v.eq_ignore_ascii_case("auto") => Ok(Cmd::Pupilles(None)),
            [v] => v.parse::<u8>().ok().filter(|p| *p <= 100)
                .map(|p| Cmd::Pupilles(Some(p))).ok_or_else(|| "Ouverture attendue entre 0 et 100.".to_string()),
            _ => Err("Utilisez pupilles auto ou pupilles 0..100.".into()),
        },

        "peau" => match args.as_slice() {
            [quality] => match quality.to_lowercase().as_str() {
                "off" => Ok(Cmd::Peau(0)),
                "faible" | "low" => Ok(Cmd::Peau(1)),
                "on" | "elevee" | "élevée" | "high" => Ok(Cmd::Peau(2)),
                "ultra" => Ok(Cmd::Peau(3)),
                _ => Err("Utilisez peau off, faible, élevée ou ultra.".into()),
            },
            [mode, value] if mode.eq_ignore_ascii_case("sang") => {
                if value.eq_ignore_ascii_case("auto") {
                    Ok(Cmd::Sang(None))
                } else {
                    value.parse::<u8>().ok().filter(|v| *v <= 100)
                        .map(|v| Cmd::Sang(Some(v)))
                        .ok_or_else(|| "Utilisez peau sang auto ou un pourcentage de 0 à 100.".into())
                }
            }
            _ => Err("peau on|off|faible|elevee|ultra ou peau sang auto|0..100".into()),
        },

        "modeles" | "modèles" | "models" => match args.as_slice() {
            [] => Ok(Cmd::Models(None)),
            [s] => match s.parse() {
                Ok(n @ 0..=3) => Ok(Cmd::Models(Some(n))),
                _ => Err("Utilisez modeles 0, 1, 2 ou 3.".into()),
            },
            _ => Err("Utilisez modeles, ou modeles 0, 1, 2 ou 3.".into()),
        },
        "memoire" | "mémoire" => Ok(Cmd::Memoire),
        "textures" => match args.as_slice() {
            [] => Ok(Cmd::Textures(None)),
            [s] => match s.parse() {
                Ok(n @ 0..=3) => Ok(Cmd::Textures(Some(n))),
                _ => Err("Utilisez textures 0 (512), 1 (1K), 2 (2K) ou 3 (4K).".into()),
            },
            _ => Err("Utilisez textures, ou textures 0 (512), 1 (1K), 2 (2K) ou 3 (4K).".into()),
        },
        "reflets" => match args.as_slice() {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Reflets(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Reflets(false)),
            _ => Err("Utilisez reflets on ou reflets off.".into()),
        },

        "matieres" | "matières" => match args.as_slice() {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Matieres(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Matieres(false)),
            _ => Err("Utilisez matieres on ou matieres off.".into()),
        },

        "lissage" | "taa" => match args.as_slice() {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Lissage(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Lissage(false)),
            _ => Err("Utilisez lissage on ou lissage off.".into()),
        },

        "fsr" => {
            let scale = args.get(1).map(|s| s.trim_end_matches('%').parse::<u32>());
            match (args.first().map(|s| s.parse::<u8>()), scale) {
                (Some(Ok(n @ (0 | 1 | 3))), None) if args.len() == 1 => Ok(Cmd::Fsr(n, None)),
                (Some(Ok(n @ (0 | 1 | 3))), Some(Ok(p @ 50..=100))) if args.len() == 2 => Ok(Cmd::Fsr(n, Some(p))),
                _ => Err("Utilisez fsr 0, 1 ou 3, puis au besoin l'échelle de 50 à 100.".into()),
            }
        }

        "rebonds" | "sondes" => match args.as_slice() {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Rebonds(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Rebonds(false)),
            _ => Err("Utilisez rebonds on ou rebonds off.".into()),
        },

        "tm" | "togglemenus" => Ok(Cmd::ToggleMenus),

        "raytracing" | "rt" => match args.as_slice() {
            [n] => match n.parse() {
                Ok(level @ 0..=3) => Ok(Cmd::LancerDeRayons(level)),
                _ => Err("raytracing 0|1|2|3".to_string()),
            },
            _ => Err("raytracing 0|1|2|3".to_string()),
        },
        "nuages" | "relief" => {
            let on = match args.as_slice() {
                [a] if a.eq_ignore_ascii_case("on") => true,
                [a] if a.eq_ignore_ascii_case("off") => false,
                _ => return Err(format!("Utilisez {verb} on ou {verb} off.")),
            };
            Ok(if verb.eq_ignore_ascii_case("nuages") { Cmd::Nuages(on) } else { Cmd::Relief(on) })
        }
        "rayons" | "air" => match args.as_slice() {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Rayons(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Rayons(false)),
            _ => Err("Utilisez rayons on ou rayons off.".into()),
        },

        "teinte" => match args.as_slice() {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Teinte(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Teinte(false)),
            _ => Err("Utilisez teinte on ou teinte off.".into()),
        },
        "adaptation" => match args.as_slice() {
            [] => Ok(Cmd::Adaptation(None)),
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Adaptation(Some(true))),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Adaptation(Some(false))),
            _ => Err("Utilisez adaptation, adaptation on ou adaptation off.".into()),
        },
        "herbe" => match args.as_slice() {
            [a] if matches!(a.parse::<u8>(), Ok(0..=2)) => Ok(Cmd::Herbe(a.parse().unwrap_or_default())),
            _ => Err("Utilisez herbe 0 (celle du jeu), 1 (fournie) ou 2 (dense).".into()),
        },
        "humeur" => match args.first().map(|a| a.parse::<u32>()) {
            Some(Ok(emotion @ 1..=7)) => {
                let strength = if args.len() > 1 { number(1, "la force, de 0 à 1")? } else { 1.0 };
                Ok(Cmd::Humeur(Some((emotion, strength.clamp(0.0, 1.0)))))
            }
            None => Ok(Cmd::Humeur(None)),
            Some(Err(_)) if args[0].eq_ignore_ascii_case("off") => Ok(Cmd::Humeur(None)),
            _ => Err("humeur 1 à 7 [force] (colère, dégoût, peur, tristesse, joie, surprise, douleur), ou humeur off.".into()),
        },
        "aisance" => match args.as_slice() {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Aisance(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Aisance(false)),
            [what, level] if ["arme", "corps", "coups", "pieds"].contains(&what.to_lowercase().as_str()) => match level.parse() {
                Ok(level @ 0..=3) => Ok(Cmd::Ampleur(what.to_lowercase(), level)),
                _ => Err("L'ampleur va de 0 (aucun) à 3 (ample).".into()),
            },
            _ => Err("Utilisez aisance on, aisance off, ou aisance arme|corps|coups|pieds 0 à 3.".into()),
        },

        "regarder" => Ok(Cmd::Regarder(number(0, "le lacet")?, number(1, "l'inclinaison")?)),
        "interieurs" | "intérieurs" | "vitres" | "fenetres" | "fenêtres" => match args.as_slice() {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Interieurs(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Interieurs(false)),
            _ => Err("Utilisez interieurs on ou interieurs off.".into()),
        },

        "normales" => match args.as_slice() {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::Normales(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::Normales(false)),
            _ => Err("Utilisez normales on ou normales off.".into()),
        },

        "ombres" | "shadows" if args.first().is_some_and(|a| a.eq_ignore_ascii_case("lampes")) => match args[1..] {
            [a] if a.eq_ignore_ascii_case("on") => Ok(Cmd::OmbresLampes(true)),
            [a] if a.eq_ignore_ascii_case("off") => Ok(Cmd::OmbresLampes(false)),
            _ => Err("Utilisez ombres lampes on ou ombres lampes off.".into()),
        },

        "ombres" | "shadows" => {
            let side = number(0, "la finesse en texels")?;
            match side == 0.0 || (128.0..=8192.0).contains(&side) {
                true => Ok(Cmd::Ombres(side as u32)),
                false => Err(format!("La finesse va de 128 à 8192 texels, ou 0 pour éteindre — pas {side}.")),
            }
        }

        "expo" | "exposure" | "luminosite" | "luminosité" => {
            let bias = number(0, "la correction")?;
            match (0.05..=8.0).contains(&bias) {
                true => Ok(Cmd::Expo(bias)),
                false => Err(format!("La correction va de 0,05 à 8, pas {bias}.")),
            }
        }

        "bloom" | "halo" => {
            let force = number(0, "la force")?;
            match (0.0..=4.0).contains(&force) {
                true => Ok(Cmd::Bloom(force)),
                false => Err(format!("La force va de 0 à 4, pas {force}.")),
            }
        }

        "vent" | "wind" => {
            let force = number(0, "la force")?;
            match (0.0..=8.0).contains(&force) {
                true => Ok(Cmd::Vent(force)),
                false => Err(format!("La force va de 0 à 8, pas {force}.")),
            }
        }

        "culling" => match args.first().map(|a| a.to_lowercase()) {
            None => Ok(Cmd::Culling(None)),
            Some(a) if matches!(a.as_str(), "on" | "oui" | "1") => Ok(Cmd::Culling(Some(true))),
            Some(a) if matches!(a.as_str(), "off" | "non" | "0") => Ok(Cmd::Culling(Some(false))),
            Some(a) => Err(format!("'{a}' : on ou off.")),
        },

        "capture" | "screenshot" => Ok(Cmd::Capture),
        "erase" | "clear" | "cls" => Ok(Cmd::Effacer),
        "quit" | "exit" => Ok(Cmd::Quitter),

        other => Err(format!("Commande '{other}' inconnue. Tapez aide pour la liste.")),
    }
}

/// Les lignes qu'affiche `aide`, chacune sous la forme (commande, ce qu'elle fait).
pub const HELP: &[(&str, &str)] = &[
    ("help", "cette liste"),
    ("gamemode 1 | 2", "à pied, ou vol libre"),
    ("tp <x> <y> <z>", "se poser à une position du monde"),
    ("setav <nom> <n>", "régler une compétence ou un membre, par exemple setav LeftMobilityCondition 0"),
    ("getav <membre>", "lire la santé d'un membre, par exemple getav PerceptionCondition"),
    ("vats", "visée (V) : cible gauche/droite, membre haut/bas, Entrée attaque, E joue la file"),
    ("touche <nom> [s]", "tenir une touche enfoncée : touche e, touche d 0,5"),
    ("tenir <nom>", "la garder enfoncée jusqu'à ce qu'on y appuie"),
    ("souris <x> <y>", "poser la souris, de 0 à 1 sur chaque axe"),
    ("regarder <lacet> <inclinaison>", "tourner la tête, en degrés"),
    ("devant <numéro>", "se poser devant une porte, un coffre, quelqu'un"),
    ("portrait <numéro> [distance] [angle]", "face au visage de quelqu'un de proche"),
    ("tuer <numéro>", "tuer un habitant"),
    ("demembrer <numéro> <membre> [eclate]", "lui arracher un membre : 1 la tête, 3 et 5 les bras, 7 et 10 les jambes"),
    ("aller <numéro> <x> <y> <z>", "envoyer quelqu'un à pied quelque part"),
    ("troc <numéro>", "commercer avec un marchand"),
    ("enable | disable <numéro>", "faire venir ou disparaître une référence"),
    ("karma <n>", "gagner ou perdre du karma"),
    ("renommee | infamie <REPU> <n>", "réputation : infamie RepNVNCR 20"),
    ("where", "position, cellule et heure courantes"),
    ("musique", "ce qui joue, et pourquoi"),
    ("look <lacet> <tangage>", "tourner le regard, en degrés"),
    ("activate", "activer ce qui est sous le réticule (touche E)"),
    ("accroupi", "s'accroupir ou se relever (touche Ctrl)"),
    ("time <0-24>", "régler l'heure de jeu"),
    ("ao <0-4>", "force de l'occlusion ambiante (0 l'éteint)"),
    ("ao vue | image", "montrer l'occlusion seule, ou revenir à l'image"),
    ("ciel original|atmosphere", "changer le rendu du ciel extérieur"),
    ("placeatme <base> [n] [d]", "faire venir une doublure du lieu, une mine ou une explosion, à d unités"),
    ("effet <nom> [ms]", "terre, pierre, bois, métal, verre, eau, sang, canon, explosion"),
    ("yeux on|off", "cornée, film lacrymal et iris réactif"),
    ("pupilles auto|0..100", "ouverture automatique ou aperçu du minimum au maximum"),
    ("peau on|off|faible|elevee|ultra", "éclairage de la peau (on = élevée)"),
    ("peau sang auto|0..100", "aperçu de la circulation sur tous les personnages, sans changer les PV"),
    ("reflets on|off", "reflets des métaux et des vitres, reflets du décor sur l’eau"),
    ("matieres on|off", "réponse de chaque matière à la lumière : rugosité, métal, translucidité"),
    ("modeles [0|1|2|3]", "finesse des modèles, tout de suite (origine, moyenne, élevée, ultra)"),
    ("memoire", "ce qui occupe la mémoire de la carte graphique"),
    ("textures [0..3]", "taille des textures (512, 1K, 2K, 4K)"),
    ("teinte on|off", "teinte d'origine du jeu, dehors et dans les pièces"),
    ("adaptation [on|off]", "exposition qui suit la lumière de ce qu'on regarde ; seul, dit où elle en est"),
    ("herbe 0|1|2", "celle du jeu, fournie, dense"),
    ("aisance on|off", "animations améliorées : pieds au sol, élan, regard, coups"),
    ("humeur <1..7> [force]", "expression des visages : colère, dégoût, peur, tristesse, joie, surprise, douleur"),
    ("aisance <quoi> 0..3", "ampleur de chacune : arme, corps, coups, pieds"),
    ("interieurs on|off", "voir dans les maisons par leurs vitres, et y entrer sans chargement"),
    ("lissage on|off", "anticrénelage temporel"),
    ("fsr 0|1|3 [échelle]", "agrandissement de la scène et taille de celle-ci, de 50 à 100 %"),
    ("rebonds on|off", "lumière que le décor se renvoie"),
    ("tm", "cacher ou montrer l'interface, pour une photo"),
    ("raytracing [0|1|2|3]", "lancer de rayons : rien, ombres, reflets, lumière indirecte"),
    ("nuages on|off", "nuages en volume et leur ombre"),
    ("relief on|off", "creux des sols, des murs et des routes"),
    ("rayons on|off", "rayons de soleil et faisceaux dans l'air"),
    ("normales on|off", "relief et reflets des matériaux"),
    ("shadows <n>", "finesse des ombres portées, en texels (0 les éteint)"),
    ("ombres lampes on|off", "ombres portées par les lampes, à l'intérieur"),
    ("expo <0.05-8>", "corriger la luminosité, en multiple de l'exposition de l'heure"),
    ("bloom <0-4>", "force du débordement des sources vives (0 l'éteint)"),
    ("vent <0-8>", "force du vent, en multiple de celle de la météo (0 fige les plantes)"),
    ("culling [on|off]", "élimination hors champ"),
    ("additem <objet> [n]", "mettre n objets dans le sac (nom d'éditeur ou FormID)"),
    ("script <ligne>", "exécuter une ligne de script du jeu ; ref00162BD6 y désigne quelqu'un sans nom"),
    ("equipitem [objet]", "prendre une arme du sac en main ou enfiler une tenue ; seul, ranger l'arme"),
    ("tirer", "un coup de détente, comme un clic gauche"),
    ("viser", "porter l'arme à l'œil ou la baisser, comme le clic droit ; au corps à corps, lever la garde"),
    ("puissant [sens]", "un coup puissant au corps à corps, comme le clic gauche tenu (avant, arriere, gauche, droite)"),
    ("attendre <s>", "laisser passer le temps de jeu, jusqu'à 60 secondes"),
    ("pv <n>", "régler les points de vie du joueur (0 le tue)"),
    ("vue [angle]", "passer à la troisième personne, ou revenir à la vue subjective (F) ; l'angle fait tourner la caméra autour du joueur"),
    ("playgroup [groupe]", "faire jouer un groupe (forward, fastleft, turnright…) aux habitants ici"),
    ("capture", "enregistrer screenshot.png"),
    ("talk <réf> [sujet]", "engager la conversation (ex. DocMitchellREF), sur un sujet au choix"),
    ("casino <jeu> [casino]", "s'asseoir à une table : blackjack, machine ou roulette"),
    ("vigueur [page]", "ouvrir le testeur S.P.E.C.I.A.L. (page 0 à 8)"),
    ("competences", "choisir les trois compétences marquées"),
    ("traits", "choisir jusqu'à deux traits"),
    ("reflectron [ligne…]", "se refaire un visage, et y choisir des lignes"),
    ("erase", "vider le journal"),
    ("quit", "fermer le jeu"),
];

/// L'état de la console : ce qui est écrit, ce qui a été écrit, et où l'on regarde dedans.
#[derive(Default)]
pub struct Console {
    pub open: bool,
    input: String,
    /// Le journal, du plus ancien au plus récent.
    lines: Vec<String>,
    /// Repère de la prochaine ligne, indépendant des effacements du journal.
    written: usize,
    /// Les commandes déjà lancées, rappelables aux flèches.
    history: Vec<String>,
    /// Position dans l'historique. `history.len()` désigne la ligne en cours de saisie.
    recall: usize,
    /// Lignes masquées sous le bas du journal, quand on remonte dedans.
    scroll: f32,
    /// Temps écoulé, pour le clignotement du curseur.
    blink: f32,
}

impl Console {
    /// Ouvre ou ferme la console. Renvoie son nouvel état.
    pub fn toggle(&mut self) -> bool {
        self.open = !self.open;
        if self.open && self.lines.is_empty() {
            self.print("Console REngine. Tapez aide pour la liste des commandes.");
        }
        self.scroll = 0.;
        self.blink = 0.0;
        self.open
    }

    /// Ajoute une ligne au journal. Les retours à la ligne sont éclatés : une commande qui
    /// répond sur plusieurs lignes n'a pas à s'en occuper.
    pub fn print(&mut self, text: impl AsRef<str>) {
        for line in text.as_ref().split('\n') {
            self.lines.push(line.to_string());
            self.written += 1;
        }
        let excess = self.lines.len().saturating_sub(MAX_LINES);
        self.lines.drain(..excess);
        // Une nouvelle ligne ramène en bas : sinon le texte s'écrit hors de vue.
        self.scroll = 0.;
    }

    /// Nombre de lignes écrites depuis le début de la session.
    pub fn line_count(&self) -> usize {
        self.written
    }

    /// Les lignes écrites depuis le relevé `count`.
    ///
    /// Si les plus anciennes se sont effacées entre-temps, rend tout ce qui reste plutôt que rien.
    pub fn lines_since(&self, count: usize) -> &[String] {
        let added = self.written.saturating_sub(count);
        &self.lines[self.lines.len().saturating_sub(added)..]
    }

    pub fn clear_log(&mut self) {
        self.lines.clear();
        self.scroll = 0.;
    }

    /// Ajoute au texte saisi les caractères que le clavier a produits.
    ///
    /// On prend le **texte** de l'événement et non le code de la touche : c'est lui, et lui seul,
    /// qui tient compte de la disposition du clavier et des touches mortes. Une console qui lit
    /// les codes de touches ferait taper `qwerty` à un clavier azerty.
    pub fn type_text(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control()) {
            self.input.push(c);
        }
    }

    pub fn backspace(&mut self) {
        self.input.pop();
    }

    /// Valide la ligne et la rend, si elle n'est pas vide. Elle est écrite au journal telle
    /// quelle, précédée de son invite : on doit pouvoir relire ce qu'on a tapé.
    pub fn submit(&mut self) -> Option<String> {
        let line = std::mem::take(&mut self.input);
        self.recall = self.history.len();
        if line.trim().is_empty() {
            return None;
        }
        self.print(format!("> {line}"));
        // Deux fois la même commande d'affilée n'encombre pas l'historique.
        if self.history.last().map(String::as_str) != Some(line.as_str()) {
            self.history.push(line.clone());
        }
        self.recall = self.history.len();
        Some(line)
    }

    /// Remonte (`-1`) ou redescend (`+1`) dans les commandes déjà tapées.
    pub fn recall(&mut self, delta: i32) {
        if self.history.is_empty() {
            return;
        }
        let target = (self.recall as i32 + delta).clamp(0, self.history.len() as i32) as usize;
        self.recall = target;
        // Redescendu tout en bas : on retrouve une ligne vierge, pas la dernière commande.
        self.input = self.history.get(target).cloned().unwrap_or_default();
    }

    /// Fait défiler le journal. Positif = vers le passé.
    pub fn scroll_by(&mut self, delta: f32) {
        // Garder les fractions de ligne d'un pavé tactile entre deux événements.
        if delta.is_finite() {
            self.scroll = (self.scroll + delta).clamp(0., self.lines.len().saturating_sub(1) as f32);
        }
    }

    pub fn tick(&mut self, dt: f32) {
        self.blink = (self.blink + dt) % 1.0;
    }

    /// Dessine le bandeau par-dessus tout le reste.
    pub fn draw(&self, list: &mut DrawList, screen: (u32, u32), palette: &Palette) {
        if !self.open {
            return;
        }
        let [width, height] = crate::render::ui::canvas_size(screen.0, screen.1);
        let color = palette.pipboy;

        // Le bandeau grandit avec ce qu'il contient, jusqu'à sa part maximale de l'écran : une
        // console qu'on vient d'ouvrir ne doit pas voiler la moitié du désert pour deux lignes.
        let ceiling = height * (1.0 - PANEL_SHARE);
        let wanted = height - (PADDING * 2.0 + (self.visible_count() + 1) as f32 * LINE_HEIGHT);
        let top = wanted.max(ceiling);

        // Noir à 92 % : le mélange se fait en linéaire, où une opacité de 85 % laisse encore
        // passer plus de 40 % de la clarté une fois réencodée pour l'écran. Le désert de midi
        // est assez lumineux pour rendre le texte illisible par-dessus.
        list.rect(Rect::new(0.0, top, width, height - top), Color::BLACK.alpha(0.92));
        // Un filet en haut : c'est ce qui distingue un bandeau d'un simple assombrissement.
        list.rect(Rect::new(0.0, top, width, 2.0), color.dim(0.8));

        let text_width = width - 2.0 * PADDING;
        let prompt_y = height - PADDING - LINE_HEIGHT;

        // Le journal, du bas vers le haut : la ligne la plus récente est juste au-dessus de
        // l'invite, et remplir dans ce sens évite d'avoir à savoir combien de lignes tiennent.
        let mut y = prompt_y - LINE_HEIGHT;
        let visible = self.visible_count();
        for line in self.lines[..visible].iter().rev() {
            if y < top + PADDING {
                break;
            }
            list.text(
                Rect::new(PADDING, y, text_width, LINE_HEIGHT),
                line.clone(),
                FontId::SMALL,
                // Ce que le joueur a tapé se distingue de ce que le moteur répond.
                match line.starts_with('>') {
                    true => color,
                    false => color.dim(0.72),
                },
                Align::Left,
            );
            y -= LINE_HEIGHT;
        }

        // L'invite. Le curseur clignote à une demi-seconde, et fait partie de la chaîne : le
        // calque 2D n'a pas de quoi mesurer un texte, donc pas de quoi placer un rectangle au
        // bout d'une ligne de longueur inconnue.
        let caret = if self.blink < 0.5 { "_" } else { " " };
        list.text(
            Rect::new(PADDING, prompt_y, text_width, LINE_HEIGHT),
            format!("> {}{caret}", self.input),
            FontId::SMALL,
            color,
            Align::Left,
        );

        let skipped = self.lines.len() - visible;
        if skipped > 0 {
            list.text(
                Rect::new(PADDING, top + 6.0, text_width, LINE_HEIGHT),
                format!("^ {skipped} ligne(s) plus bas"),
                FontId::SMALL,
                color.dim(0.55),
                Align::Right,
            );
        }
    }

    /// Nombre de lignes de journal que le bandeau doit loger, défilement compris.
    fn visible_count(&self) -> usize {
        self.lines.len().saturating_sub(self.scroll.round() as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slash_is_optional_and_the_case_free() {
        assert_eq!(parse("/AIDE"), Ok(Cmd::Aide));
        assert_eq!(parse("  aide  "), Ok(Cmd::Aide));
        assert_eq!(parse("?"), Ok(Cmd::Aide));
    }

    /// Les deux formes que le joueur a en tête : le numéro, et le mot.
    #[test]
    fn game_mode_answers_to_its_number_and_to_its_name() {
        assert_eq!(parse("/gamemode 1"), Ok(Cmd::GameMode(Mode::FirstPerson)));
        assert_eq!(parse("gamemode 2"), Ok(Cmd::GameMode(Mode::God)));
        assert_eq!(parse("mode vol"), Ok(Cmd::GameMode(Mode::God)));
        assert_eq!(parse("mode pied"), Ok(Cmd::GameMode(Mode::FirstPerson)));
    }

    /// Un argument manquant doit dire lequel, pas « erreur de syntaxe ».
    #[test]
    fn a_missing_argument_says_which_one() {
        let message = parse("tp 10 20").unwrap_err();
        assert!(message.contains("altitude"), "message peu utile : {message}");
        assert!(parse("gamemode").unwrap_err().contains("vol libre"));
    }

    /// La virgule décimale : c'est celle du clavier de l'utilisateur.
    #[test]
    fn a_comma_works_as_a_decimal_point() {
        assert_eq!(parse("musique"), Ok(Cmd::Musique));
        assert_eq!(parse("heure 7,5"), Ok(Cmd::Heure(7.5)));
        assert_eq!(parse("tp -51200,5 -2048 8400"), Ok(Cmd::Teleport([-51200.5, -2048.0, 8400.0])));
    }

    #[test]
    fn out_of_range_values_are_refused_with_their_bounds() {
        assert!(parse("heure 25").unwrap_err().contains("0 à 24"));
        assert!(parse("ao 9").unwrap_err().contains("0 à 4"));
        assert_eq!(parse("ao 0"), Ok(Cmd::Occlusion(0.0)));
        assert_eq!(parse("ao vue"), Ok(Cmd::OcclusionVue(true)));
    }

    /// Zéro éteint les ombres, et n'est donc pas hors bornes ; entre zéro et la plus petite
    /// carte utile, en revanche, il n'y a rien à demander.
    #[test]
    fn brightness_and_bloom_stay_within_reach() {
        assert_eq!(parse("expo 1.4"), Ok(Cmd::Expo(1.4)));
        assert_eq!(parse("luminosite 0.5"), Ok(Cmd::Expo(0.5)));
        assert_eq!(parse("bloom 0"), Ok(Cmd::Bloom(0.0)));
        assert!(parse("expo 0").unwrap_err().contains("0,05 à 8"));
        assert!(parse("bloom 9").unwrap_err().contains("0 à 4"));
    }

    /// Le vent se coupe (pour comparer deux captures) et s'exagère (pour le voir d'un coup d'œil).
    #[test]
    fn the_wind_can_be_stilled_or_exaggerated() {
        assert_eq!(parse("vent 0"), Ok(Cmd::Vent(0.0)));
        assert_eq!(parse("wind 4"), Ok(Cmd::Vent(4.0)));
        assert!(parse("vent 12").unwrap_err().contains("0 à 8"));
        assert!(parse("vent").unwrap_err().contains("force"));
    }

    #[test]
    fn effect_preview_needs_a_live_instant() {
        assert_eq!(parse("effet MÉTAL 80"), Ok(Cmd::Effet(Effect::Metal, 80)));
        assert_eq!(parse("effet eau"), Ok(Cmd::Effet(Effect::Water, 0)));
        assert_eq!(parse("effet canon 239"), Ok(Cmd::Effet(Effect::Muzzle, 239)));
        for cmd in ["effet", "effet ? 30", "effet eau -10", "effet canon 240", "effet bois 10 20"] {
            assert!(parse(cmd).is_err());
        }
    }

    #[test]
    fn sky_mode_requires_one_known_choice() {
        assert_eq!(parse("ciel Original"), Ok(Cmd::Ciel(SkyMode::Original)));
        for cmd in ["ciel atmosphere", "ciel ATMOSPHÈRE"] {
            assert_eq!(parse(cmd), Ok(Cmd::Ciel(SkyMode::Atmosphere)));
        }
        for cmd in ["ciel", "ciel inconnu", "ciel original atmosphere"] {
            assert!(parse(cmd).is_err());
        }
    }

    #[test]
    fn eyes_and_pupil_preview_require_a_single_argument() {
        assert_eq!(parse("yeux On"), Ok(Cmd::Yeux(true)));
        assert_eq!(parse("yeux off"), Ok(Cmd::Yeux(false)));
        assert_eq!(parse("pupilles auto"), Ok(Cmd::Pupilles(None)));
        assert_eq!(parse("pupilles 0"), Ok(Cmd::Pupilles(Some(0))));
        assert_eq!(parse("pupilles 100"), Ok(Cmd::Pupilles(Some(100))));
        for cmd in ["yeux", "yeux off on", "pupilles", "pupilles -1", "pupilles 101", "pupilles 1 2"] {
            assert!(parse(cmd).is_err());
        }
    }

    #[test]
    fn skin_quality_and_preview_are_independent() {
        assert_eq!(parse("peau on"), Ok(Cmd::Peau(2)));
        assert_eq!(parse("peau ÉLEVÉE"), Ok(Cmd::Peau(2)));
        assert_eq!(parse("peau faible"), Ok(Cmd::Peau(1)));
        assert_eq!(parse("peau ultra"), Ok(Cmd::Peau(3)));
        assert_eq!(parse("peau off"), Ok(Cmd::Peau(0)));
        assert_eq!(parse("peau sang auto"), Ok(Cmd::Sang(None)));
        assert_eq!(parse("peau sang 0"), Ok(Cmd::Sang(Some(0))));
        assert_eq!(parse("peau sang 100"), Ok(Cmd::Sang(Some(100))));
        for cmd in ["peau", "peau sang -1", "peau sang 101", "peau on off"] {
            assert!(parse(cmd).is_err());
        }
    }

    #[test]
    fn model_detail_can_be_queried_or_set_to_three_levels() {
        assert_eq!(parse("modeles"), Ok(Cmd::Models(None)));
        assert_eq!(parse("models 0"), Ok(Cmd::Models(Some(0))));
        assert_eq!(parse("modèles 1"), Ok(Cmd::Models(Some(1))));
        assert_eq!(parse("modeles 2"), Ok(Cmd::Models(Some(2))));
        assert_eq!(parse("modeles 3"), Ok(Cmd::Models(Some(3))));
        assert_eq!(parse("textures 3"), Ok(Cmd::Textures(Some(3))));
        assert_eq!(parse("textures"), Ok(Cmd::Textures(None)));
        assert!(parse("textures 4").is_err());
        for cmd in ["modeles 4", "modeles -1", "modeles 1 2", "modeles ?"] {
            assert!(parse(cmd).is_err());
        }
    }

    #[test]
    fn reflections_require_a_single_switch() {
        assert_eq!(parse("reflets off"), Ok(Cmd::Reflets(false)));
        assert_eq!(parse("reflets ON"), Ok(Cmd::Reflets(true)));
        assert!(parse("reflets").is_err());
        assert!(parse("reflets on off").is_err());
    }

    #[test]
    fn matters_require_a_single_switch() {
        assert_eq!(parse("matieres off"), Ok(Cmd::Matieres(false)));
        assert_eq!(parse("matières ON"), Ok(Cmd::Matieres(true)));
        assert!(parse("matieres").is_err());
        assert!(parse("matieres on off").is_err());
    }

    #[test]
    fn windows_require_a_single_switch() {
        assert_eq!(parse("vitres on"), Ok(Cmd::Interieurs(true)));
        assert_eq!(parse("intérieurs on"), Ok(Cmd::Interieurs(true)));
        assert_eq!(parse("fenêtres OFF"), Ok(Cmd::Interieurs(false)));
        assert!(parse("vitres").is_err());
        assert_eq!(parse("teinte ON"), Ok(Cmd::Teinte(true)));
        assert_eq!(parse("herbe 2"), Ok(Cmd::Herbe(2)));
        assert!(parse("herbe 3").is_err());
        assert!(parse("teinte").is_err());
        assert_eq!(parse("adaptation Off"), Ok(Cmd::Adaptation(Some(false))));
        assert_eq!(parse("adaptation"), Ok(Cmd::Adaptation(None)));
        assert!(parse("adaptation 2").is_err());
        assert_eq!(parse("lissage off"), Ok(Cmd::Lissage(false)));
        assert_eq!(parse("humeur 5 0.5"), Ok(Cmd::Humeur(Some((5, 0.5)))));
        assert_eq!(parse("humeur off"), Ok(Cmd::Humeur(None)));
        assert!(parse("humeur 8").is_err() && parse("humeur gai").is_err());
        assert_eq!(parse("raytracing 3"), Ok(Cmd::LancerDeRayons(3)));
        assert!(parse("raytracing 4").is_err());
        assert_eq!(parse("nuages off"), Ok(Cmd::Nuages(false)));
        assert_eq!(parse("relief on"), Ok(Cmd::Relief(true)));
        assert!(parse("relief").is_err());
        assert_eq!(parse("rayons off"), Ok(Cmd::Rayons(false)));
        assert!(parse("lissage").is_err());
        assert_eq!(parse("fsr 3 67"), Ok(Cmd::Fsr(3, Some(67))));
        assert_eq!(parse("fsr 0"), Ok(Cmd::Fsr(0, None)));
        assert!(["fsr", "fsr 2", "fsr 3 20", "fsr 3 67 1"].iter().all(|line| parse(line).is_err()));
        assert_eq!(parse("rebonds off"), Ok(Cmd::Rebonds(false)));
        assert_eq!(parse("rayons ON"), Ok(Cmd::Rayons(true)));
        assert_eq!(parse("TM"), Ok(Cmd::ToggleMenus));
    }

    #[test]
    fn normal_maps_require_a_single_switch() {
        assert_eq!(parse("normales off"), Ok(Cmd::Normales(false)));
        assert_eq!(parse("normales ON"), Ok(Cmd::Normales(true)));
        assert!(parse("normales").is_err());
        assert!(parse("normales oui").is_err());
        assert!(parse("normales on off").is_err());
    }

    #[test]
    fn shadow_resolution_accepts_zero_but_not_a_useless_map() {
        assert_eq!(parse("ombres 0"), Ok(Cmd::Ombres(0)));
        assert_eq!(parse("shadows 4096"), Ok(Cmd::Ombres(4096)));
        assert_eq!(parse("ombres lampes off"), Ok(Cmd::OmbresLampes(false)));
        assert_eq!(parse("ombres LAMPES on"), Ok(Cmd::OmbresLampes(true)));
        assert!(parse("ombres lampes").is_err());
        assert!(parse("ombres lampes on off").is_err());
        assert!(parse("ombres 16").unwrap_err().contains("128 à 8192"));
        assert!(parse("ombres").unwrap_err().contains("finesse"));
    }

    #[test]
    fn culling_toggles_without_argument_and_obeys_with_one() {
        assert_eq!(parse("culling"), Ok(Cmd::Culling(None)));
        assert_eq!(parse("culling off"), Ok(Cmd::Culling(Some(false))));
        assert_eq!(parse("culling oui"), Ok(Cmd::Culling(Some(true))));
    }

    /// La forme du jeu d'origine, préfixe compris, et la forme courte.
    #[test]
    fn limb_values_accept_script_names_and_keep_skill_commands() {
        assert_eq!(parse("player.getav BrainCondition"), Ok(Cmd::Membre(31, None)));
        assert_eq!(parse("SetAV RightAttackCondition 53,5"), Ok(Cmd::Membre(28, Some(53.5))));
        assert_eq!(parse("setav leftmobilitycondition -5"), Ok(Cmd::Membre(29, Some(0.))));
        assert_eq!(parse("player.setav Dehydration 1500"), Ok(Cmd::Membre(73, Some(1000.))));
        assert_eq!(parse("sethardcore 1"), Ok(Cmd::Hardcore(true)));
        assert!(parse("setav PerceptionCondition NaN").is_err());
        assert!(matches!(parse("setav lockpick 50"), Ok(Cmd::Competence(_, 50))));
    }

    #[test]
    fn additem_accepts_the_player_prefix_and_a_count() {
        assert_eq!(parse("player.placeatme Mine 2 300"), Ok(Cmd::Appeler("Mine".into(), 2, 300.0)));
        assert!(parse("placeatme").is_err());
        assert_eq!(parse("aller 000E288C 1 2.5 -3"), Ok(Cmd::Aller(0xE288C, [1.0, 2.5, -3.0])));
        assert!(parse("aller 000E288C 1 2").is_err());
        assert_eq!(parse("player.additem f 100"), Ok(Cmd::AjouterObjet("f".into(), 100)));
        assert_eq!(parse("additem Stimpak"), Ok(Cmd::AjouterObjet("Stimpak".into(), 1)));
        assert_eq!(parse("additem Stimpak -2"), Ok(Cmd::AjouterObjet("Stimpak".into(), -2)));
        assert!(parse("additem").is_err());
        assert!(parse("additem Stimpak deux").is_err());
        assert_eq!(parse("player.equipitem WeapNVVarmintRifle"), Ok(Cmd::Equiper(Some("WeapNVVarmintRifle".into()))));
        assert_eq!(parse("equiper"), Ok(Cmd::Equiper(None)));
        assert_eq!(parse("tirer"), Ok(Cmd::Tirer));
        assert_eq!(parse("attendre 1.5"), Ok(Cmd::Attendre(1.5)));
        assert_eq!(parse("attendre 600"), Ok(Cmd::Attendre(60.0)));
        assert_eq!(parse("player.rewardxp 250"), Ok(Cmd::Experience(250)));
        assert_eq!(parse("utiliser Stimpak"), Ok(Cmd::Utiliser("Stimpak".into())));
        assert!(parse("aptitude").is_err());
        assert_eq!(parse("pv 12"), Ok(Cmd::Pv(12.0)));
        assert_eq!(parse("pv -3"), Ok(Cmd::Pv(0.0)));
        assert!(parse("attendre").is_err());
        assert_eq!(parse("playgroup Forward"), Ok(Cmd::JouerGroupe(Some("Forward".into()))));
        assert_eq!(parse("playgroup"), Ok(Cmd::JouerGroupe(None)));
        assert_eq!(parse("vue"), Ok(Cmd::Vue(None)));
        assert_eq!(parse("vue 90"), Ok(Cmd::Vue(Some(90.0))));
    }

    #[test]
    fn an_unknown_command_points_to_the_help() {
        assert!(parse("bidule").unwrap_err().contains("aide"));
    }

    /// La saisie doit venir du texte du clavier, et n'accepter que de l'imprimable : sinon un
    /// retour chariot ou une touche de fonction laisserait un carré dans la ligne.
    #[test]
    fn typing_keeps_letters_and_drops_control_characters() {
        let mut console = Console::default();
        console.type_text("héure\r\n");
        console.type_text(" 7");
        assert_eq!(console.input, "héure 7");
        console.backspace();
        assert_eq!(console.input, "héure ");
    }

    /// Valider vide la ligne, l'écrit au journal et la met dans l'historique.
    #[test]
    fn submitting_logs_the_line_and_remembers_it() {
        let mut console = Console::default();
        console.type_text("aide");
        assert_eq!(console.submit().as_deref(), Some("aide"));
        assert!(console.input.is_empty());
        assert_eq!(console.lines.last().unwrap(), "> aide");
        assert!(console.submit().is_none(), "une ligne vide ne lance rien");
    }

    /// La flèche haut remonte dans les commandes, la flèche bas revient à une ligne vierge.
    #[test]
    fn the_arrows_walk_through_past_commands() {
        let mut console = Console::default();
        for line in ["aide", "ou"] {
            console.type_text(line);
            console.submit();
        }
        console.recall(-1);
        assert_eq!(console.input, "ou");
        console.recall(-1);
        assert_eq!(console.input, "aide");
        console.recall(-1);
        assert_eq!(console.input, "aide", "on ne remonte pas plus haut que la première");
        console.recall(1);
        console.recall(1);
        assert_eq!(console.input, "", "tout en bas, la ligne est vierge");
    }

    #[test]
    fn small_wheel_steps_move_the_log_and_stop_at_both_ends() {
        let mut c = Console::default();
        c.print("un\ndeux\ntrois\nquatre");
        c.toggle();
        for _ in 0..4 {
            c.scroll_by(0.25);
        }
        assert_eq!(c.visible_count(), 3);
        c.scroll_by(200.);
        c.scroll_by(f32::NAN);
        assert_eq!(c.visible_count(), 1);
        c.scroll_by(-1.);
        assert_eq!(c.visible_count(), 2);
        c.print("cinq");
        c.scroll_by(-1.);
        assert_eq!(c.visible_count(), 5);
        c.scroll_by(2.);
        c.toggle();
        assert_eq!(c.visible_count(), 5);
    }

    /// Le journal ne grandit pas indéfiniment.
    #[test]
    fn the_log_forgets_its_oldest_lines() {
        let mut console = Console::default();
        for i in 0..MAX_LINES + 50 {
            console.print(format!("ligne {i}"));
        }
        assert_eq!(console.lines.len(), MAX_LINES);
        assert_eq!(console.lines[0], format!("ligne {}", 50));
    }

    #[test]
    fn the_command_line_sees_replies_even_when_the_log_is_full() {
        let mut console = Console::default();
        for _ in 0..MAX_LINES - 1 {
            console.print("avant");
        }
        let before = console.line_count();
        console.print("fond\nprès");
        assert_eq!(console.lines_since(before), ["fond", "près"]);
        let next = console.line_count();
        console.print("total");
        assert_eq!(console.lines_since(next), ["total"]);
        assert_eq!(console.lines_since(0).len(), MAX_LINES);
        console.clear_log();
        assert!(console.lines_since(next).is_empty());
        console.print("suite");
        assert_eq!(console.lines_since(next), ["suite"]);
    }

    /// Une réponse sur plusieurs lignes en fait plusieurs, sinon elle déborderait de l'écran.
    #[test]
    fn a_multi_line_answer_is_split() {
        let mut console = Console::default();
        console.print("un\ndeux\ntrois");
        assert_eq!(console.lines.len(), 3);
    }
}
