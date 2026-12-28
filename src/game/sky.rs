//! Le ciel de la Mojave : horloge de jeu, position du soleil, et interpolation des couleurs que
//! le plugin donne pour chaque moment de la journée.
//!
//! Tout vient des données du jeu, rien n'est inventé :
//!
//! - le worldspace nomme son climat (`WRLD.CNAM`) ;
//! - le climat donne les heures de lever et de coucher (`CLMT.TNAM`) et la liste des météos ;
//! - la météo donne dix familles de couleurs à six moments (`WTHR.NAM0`) et les distances de
//!   brouillard (`WTHR.FNAM`) ;
//! - la variable globale `TimeScale` donne le rapport entre le temps réel et l'heure du jeu.
//!
//! Le travail de ce module est de transformer une heure en un jeu de couleurs, ce que le fichier
//! ne fait pas : il ne donne que six instantanés, et il faut fondre de l'un à l'autre.

use crate::formats::esm::image::Look;
use crate::formats::esm::{
    Climate, EsmContents, MOON_PHASES, Weather, cloud_layer, sky_color, sky_time,
};

/// Le choix du rendu ne change ni la météo ni l'heure de la partie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkyMode {
    Original,
    #[default]
    Atmosphere,
}

impl std::str::FromStr for SkyMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_lowercase().as_str() {
            "original" => Ok(Self::Original),
            "atmosphere" | "atmosphère" => Ok(Self::Atmosphere),
            _ => Err("Le ciel attend original ou atmosphere.".into()),
        }
    }
}

/// Rapport temps réel / temps de jeu quand le plugin ne déclare pas `TimeScale`.
///
/// C'est la valeur livrée par Fallout New Vegas : une seconde réelle vaut trente secondes de jeu,
/// donc une journée entière passe en quarante-huit minutes.
const DEFAULT_TIMESCALE: f32 = 30.0;

/// Heure à laquelle une partie commence.
///
/// Le milieu de la matinée : le soleil est franchement levé, les ombres sont encore longues, et
/// c'est le moment où le paysage se lit le mieux.
const DEFAULT_HOUR: f32 = 9.0;

/// Amplitude du vent, de la météo la plus calme à la plus soufflée, en unités du jeu.
///
/// Ce sont les valeurs de `Fallout_default.ini` (`[Grass] fGrassWindMagnitudeMin` et `Max`), qui
/// ne servent de repli que si le fichier est introuvable — une installation démontée, ou le mode
/// démo. Cent vingt-cinq unités font près de deux mètres : c'est la course d'une pointe d'herbe
/// dans une bourrasque, pas le déplacement moyen d'un brin.
const DEFAULT_WIND_MIN: f32 = 5.0;
const DEFAULT_WIND_MAX: f32 = 125.0;

/// Combien de tours d'aiguille il faut au vent pour faire le tour de la rose.
///
/// Une direction fixe se remarque au bout d'une minute : toute la végétation d'un panorama ploie
/// du même côté, et rien ne bouge plus jamais que la cadence des rafales. Une rotation lente
/// suffit à rendre la chose vivante sans qu'on puisse jamais la prendre en flagrant délit — un
/// tour complet en un jour de jeu, soit quarante-huit minutes réelles au rythme de New Vegas.
const WIND_TURN_HOURS: f32 = 24.0;

/// Inclinaison de la trajectoire du soleil par rapport à la verticale, en radians.
///
/// Le soleil du désert ne passe pas exactement au zénith : lui donner une trajectoire penchée
/// évite l'éclairage vertical de midi, qui écrase tout relief.
const SUN_TILT: f32 = 0.38;

/// Ce qu'une couche de nuages devient à un instant donné.
///
/// La texture n'est pas là : elle ne dépend que de la météo, pas de l'heure, et le rendu la charge
/// une fois pour toutes au chargement de la zone.
#[derive(Debug, Clone, Copy, Default)]
pub struct CloudLayerState {
    /// Teinte de la couche, en sRGB 0..1 (`WTHR.PNAM`).
    pub color: [f32; 3],
    /// Vitesse de défilement, 0..1 (`WTHR.ONAM`).
    pub speed: f32,
}

/// Ce que devient l'atmosphère à un instant donné : les couleurs, la direction du soleil, et les
/// bornes du brouillard. C'est tout ce que le rendu a besoin de savoir du ciel.
#[derive(Debug, Clone, Copy)]
pub struct Atmosphere {
    /// Couleur au zénith, en sRGB 0..1.
    pub sky_upper: [f32; 3],
    /// Couleur à mi-hauteur.
    pub sky_lower: [f32; 3],
    /// Couleur de la bande d'horizon.
    pub horizon: [f32; 3],
    /// Teinte dont se voile le décor lointain.
    pub fog: [f32; 3],
    /// Lumière d'ambiance, celle qui remplit les faces à l'ombre.
    pub ambient: [f32; 3],
    /// Couleur de la directionnelle.
    pub sunlight: [f32; 3],
    /// Couleur du soleil seul. La même, sauf au ras de l'horizon : voir `Sky::sunbeam`.
    pub sunbeam: [f32; 3],
    /// Couleur du disque solaire.
    pub sun_disc: [f32; 3],
    /// Direction **vers** le soleil, normalisée, dans le repère du jeu (Z vers le haut).
    pub sun_direction: [f32; 3],
    /// Direction **vers** la lune, normalisée.
    pub moon_direction: [f32; 3],
    /// Visibilité de la lune, de 0 en plein jour à 1 la nuit.
    pub moon_visibility: f32,
    /// Quelle des huit textures de phase montrer. Voir `Sky::moon_phase`.
    pub moon_phase: usize,
    /// Fraction éclairée interpolée, indépendante des huit images du disque.
    pub moon_fraction: f32,
    /// Les quatre couches de nuages, dans l'ordre de dessin de `cloud_layer`.
    pub clouds: [CloudLayerState; cloud_layer::COUNT],
    /// Part du ciel que couvrent les cumulus, de 0 à 1. Voir [`cover_of`].
    pub cover: f32,
    /// Allumage de ce qui s'éclaire au soir : vitres, enseignes, réverbères. Voir [`Sky::evening`].
    pub lamps: f32,
    /// Lueur d'une ville dans l'air de la nuit, de 0 en plein désert à 1 sur le Strip. Voir [`city_glow`].
    pub city: f32,
    /// Visibilité des étoiles, de 0 en plein jour à 1 au cœur de la nuit.
    pub stars: f32,
    /// Intensité du halo autour du soleil (`WTHR.DATA`).
    pub glare: f32,
    /// Distances de début et de fin du brouillard, en unités du jeu.
    pub fog_range: (f32, f32),
    /// Exposant qui courbe la montée du brouillard. Sous 1, il s'installe vite puis se tasse.
    pub fog_power: f32,
    /// Le vent : direction horizontale unitaire, puis amplitude en unités du jeu.
    ///
    /// L'amplitude est le déplacement que subit la pointe d'un brin d'herbe au plus fort d'une
    /// rafale — c'est ainsi que le jeu d'origine gradue `fGrassWindMagnitude`, et c'est ce qui
    /// permet de reprendre ses valeurs telles quelles.
    pub wind: [f32; 3],
    /// La lumière moyenne du lieu, quand elle ne se déduit pas du ciel.
    ///
    /// Dehors, l'exposition se calcule à partir de l'ambiance et du soleil, et c'est correct : le
    /// soleil *est* la lumière. Sous un toit, ce sont les lampes posées dans la pièce, et
    /// l'ambiance seule ne les voit pas. Une cellule dont l'ambiance vaut 0,16 obtenait ainsi une
    /// exposition quatre fois et demie celle de midi — de quoi faire déborder au blanc tout ce que
    /// les artistes ont peint lumineux, à commencer par les fenêtres du Prospector Saloon, dont le
    /// bloom noyait alors la pièce entière.
    ///
    /// C'est une constante par cellule, calculée une fois au montage : rien ne dépend de ce qu'on
    /// regarde, et deux captures du même endroit restent comparables.
    pub key: Option<f32>,
    /// L'étalonnage que le jeu donne au lieu. Le rendu ne l'applique que si l'option le demande.
    pub look: Option<Look>,
}

impl Default for Atmosphere {
    /// De quoi dessiner un ciel plausible quand aucun plugin n'a été lu — le mode démo, ou une
    /// installation dont le `.esm` manque.
    fn default() -> Self {
        Self {
            sky_upper: [0.24, 0.42, 0.72],
            sky_lower: [0.52, 0.66, 0.84],
            horizon: [0.80, 0.78, 0.72],
            fog: [0.66, 0.68, 0.68],
            ambient: [0.36, 0.38, 0.44],
            sunlight: [1.0, 0.94, 0.82],
            sunbeam: [1.0, 0.94, 0.82],
            sun_disc: [1.0, 0.97, 0.90],
            sun_direction: normalize([0.45, 0.35, 0.82]),
            moon_direction: normalize([-0.45, -0.35, -0.82]),
            moon_visibility: 0.0,
            moon_phase: 0,
            moon_fraction: 0.0,
            clouds: [CloudLayerState::default(); cloud_layer::COUNT],
            cover: 0.0,
            lamps: 0.0,
            city: 0.0,
            stars: 0.0,
            glare: 0.5,
            fog_range: (12_000.0, 90_000.0),
            fog_power: 0.5,
            wind: [0.83, 0.56, 0.0],
            key: None,
            look: None,
        }
    }
}

impl Atmosphere {
    /// `1` quand le soleil est haut, `0` quand il est sous l'horizon. Sert à choisir entre les
    /// réglages de jour et de nuit du brouillard, et à éteindre le halo la nuit.
    pub fn daylight(&self) -> f32 {
        smoothstep(-0.12, 0.12, self.sun_direction[2])
    }

    /// L'atmosphère d'une cellule close, telle que son `XCLL` la décrit.
    ///
    /// Trois choses la distinguent du dehors, et toutes les trois comptent :
    ///
    /// - **Pas d'astre.** L'heure ne change rien à un couloir. Ce que le plugin appelle la
    ///   directionnelle n'est pas un soleil mais une lampe fictive, toujours plus sombre que
    ///   l'ambiance, qui empêche les murs d'être parfaitement plats. On la fait descendre d'en
    ///   haut, faute d'une direction que le format donnerait vraiment.
    /// - **Un brouillard court.** Médiane 3 750 unités contre 90 000 dehors : c'est lui qui donne
    ///   aux couloirs du jeu leur fond noyé plutôt qu'un mur net au bout.
    /// - **Un ciel qui n'en est pas un.** Le dôme reprend la teinte du brouillard : un interstice
    ///   entre deux murs montrera la brume de la pièce et non un ciel bleu au fond d'une cave.
    pub fn indoors(lighting: &crate::formats::esm::Lighting) -> Atmosphere {
        let srgb = |c: [u8; 3]| c.map(|v| f32::from(v) / 255.0);
        let fog = srgb(lighting.fog);
        Atmosphere {
            sky_upper: fog,
            sky_lower: fog,
            horizon: fog,
            fog,
            ambient: srgb(lighting.ambient),
            sunlight: srgb(lighting.directional),
            sunbeam: srgb(lighting.directional),
            sun_disc: [0.0; 3],
            sun_direction: normalize([0.20, 0.25, 0.95]),
            moon_direction: [0.0, 0.0, -1.0],
            moon_visibility: 0.0,
            stars: 0.0,
            glare: 0.0,
            // Un `XCLL` muet — 22 cellules du jeu portent des bornes nulles — laisserait le
            // brouillard tout masquer dès le premier pas. On rend alors la pièce claire.
            fog_range: match lighting.fog_far > lighting.fog_near {
                true => (lighting.fog_near, lighting.fog_far),
                false => (0.0, f32::INFINITY),
            },
            fog_power: match lighting.fog_power > 0.0 {
                true => lighting.fog_power,
                false => 1.0,
            },
            // Rien ne souffle dans une pièce fermée : la végétation d'un intérieur — les plantes
            // en pot du Lucky 38 — doit rester immobile.
            wind: [0.0; 3],
            // Rempli par l'appelant, qui seul connaît les lampes posées dans la pièce.
            key: None,
            look: None,
            ..Atmosphere::default()
        }
    }
}

/// L'horloge du jeu et la météo en cours.
pub struct Sky {
    climate: Climate,
    weather: Option<Weather>,
    /// L'étalonnage de ce monde : `NVDefaultExterior`, un orangé à 33 %, pour toute la Mojave.
    look: Option<Look>,
    /// Amplitude du vent au calme et au plus fort, en unités du jeu. Vient du `.ini` du moteur
    /// d'origine (`[Grass] fGrassWindMagnitudeMin` et `Max`), et la météo choisit entre les deux.
    wind_range: (f32, f32),
    /// Heure courante, dans `[0, 24)`.
    hour: f32,
    /// Jours écoulés depuis le début de la partie : c'est ce qui fait avancer la lune.
    day: u32,
    /// Combien d'heures de jeu passent par heure réelle.
    timescale: f32,
    /// Le temps s'écoule-t-il ? Figé pendant les menus et pour les captures.
    pub running: bool,
}

impl Default for Sky {
    fn default() -> Self {
        Self {
            climate: Climate::default(),
            weather: None,
            look: None,
            wind_range: (DEFAULT_WIND_MIN, DEFAULT_WIND_MAX),
            hour: DEFAULT_HOUR,
            day: 0,
            timescale: DEFAULT_TIMESCALE,
            running: true,
        }
    }
}

impl Sky {
    /// Construit le ciel d'un worldspace à partir de ce que le plugin en dit.
    ///
    /// La météo retenue est la première **sans condition** de la liste du climat. Les entrées
    /// portent toutes une chance de 100 %, qui ne départage personne ; mais certaines traînent une
    /// variable globale, et le jeu ne les emploie que quand il l'allume. Prendre simplement la
    /// première venue installait `NVWastelandClearNight` — la météo que la globale `VNight`
    /// réserve à la nuit — en plein midi, avec sa couche de nuages unique dont la texture
    /// `NVWastelandStarfieldSky.dds` n'existe dans aucune archive du jeu.
    pub fn new(esm: &EsmContents, worldspace: u32, wind_range: (f32, f32)) -> Self {
        let (climate, weather) = Self::over(esm, worldspace);

        let sky = Self {
            climate,
            weather,
            look: Self::look_of(esm, worldspace),
            wind_range,
            hour: DEFAULT_HOUR,
            // Le plugin date le début de la partie : `GameDaysPassed` vaut 5 dans New Vegas. La
            // lune part donc de la phase où le jeu la met, et non d'une nouvelle lune invisible.
            day: esm.global("GameDaysPassed", 0.0).clamp(0.0, 1e6) as u32,
            // Le plugin la déclare en heures de jeu par heure réelle. Une valeur nulle ou absurde
            // figerait le ciel, ce qui se remarquerait bien plus qu'un rythme un peu faux.
            timescale: esm.global("TimeScale", DEFAULT_TIMESCALE).clamp(0.0, 10_000.0),
            running: true,
        };

        match &sky.weather {
            Some(w) => println!(
                "[Ciel] Climat '{}' : lever {}, coucher {}, météo '{}' ; \
                 vent {:.0} %, soit {:.0} unités de battement ; le temps passe {:.0}x plus vite.",
                sky.climate.editor_id,
                clock(sky.climate.sunrise.0),
                clock(sky.climate.sunset.1),
                w.editor_id,
                w.wind_speed * 100.0,
                sky.wind(w.wind_speed)[2],
                sky.timescale,
            ),
            None => println!("[Ciel] Aucune météo dans le plugin : couleurs de repli."),
        }
        sky
    }

    fn over(esm: &EsmContents, worldspace: u32) -> (Climate, Option<Weather>) {
        let climate = esm.climate_of(worldspace);
        let pick = |conditional: bool| {
            climate
                .weathers
                .iter()
                .filter(|entry| (entry.global != 0) == conditional)
                .find_map(|entry| esm.weathers.get(&entry.weather))
                .cloned()
        };
        let weather = pick(false).or_else(|| pick(true));
        (climate, weather)
    }

    fn look_of(esm: &EsmContents, worldspace: u32) -> Option<Look> {
        let world = esm.worldspaces.iter().find(|w| w.form_id == worldspace)?;
        esm.looks.get(&world.look).copied()
    }

    /// Passe sous le ciel d'un autre monde, sans toucher à l'horloge. Rend `true` si le climat
    /// change : ses nuages sont alors à charger.
    pub fn travel(&mut self, esm: &EsmContents, worldspace: u32) -> bool {
        let (climate, weather) = Self::over(esm, worldspace);
        let changed = climate.editor_id != self.climate.editor_id;
        (self.climate, self.weather) = (climate, weather);
        self.look = Self::look_of(esm, worldspace);
        changed
    }

    /// Prend la météo qu'un script impose, ou retrouve celle du climat. Rend `true` si elle change : ses
    /// nuages sont alors à charger.
    pub fn impose(&mut self, esm: &EsmContents, worldspace: u32, forced: Option<u32>) -> bool {
        let wanted = forced.and_then(|form| esm.weathers.get(&form).cloned()).or_else(|| Self::over(esm, worldspace).1);
        let name = |weather: &Option<Weather>| weather.as_ref().map(|w| w.editor_id.clone());
        let changed = name(&wanted) != name(&self.weather);
        self.weather = wanted;
        changed
    }

    /// Impose une heure, par exemple pour comparer deux captures au même instant.
    /// L'heure courante, dans `[0, 24)`.
    pub fn hour(&self) -> f32 {
        self.hour
    }

    pub fn set_hour(&mut self, hour: f32) {
        self.hour = hour.rem_euclid(24.0);
    }

    /// Impose le jour de jeu, ce qui revient à choisir la phase de la lune.
    pub fn set_day(&mut self, day: u32) {
        self.day = day;
    }

    /// Jours de jeu écoulés, fraction de journée comprise.
    ///
    /// C'est ce que le langage de script appelle `GameDaysPassed`, et il le veut fractionnaire :
    /// les scripts du jeu s'en servent pour des délais de quelques heures autant que de semaines.
    pub fn days(&self) -> f32 {
        self.day as f32 + self.hour / 24.0
    }

    /// Reprend le calendrier au jour dit, fraction comprise.
    pub fn set_days(&mut self, days: f32) {
        self.day = days.max(0.0) as u32;
        self.hour = days.max(0.0).fract() * 24.0;
    }

    /// Des heures passent d'un coup, même si l'horloge est arrêtée.
    pub fn skip(&mut self, hours: f32) {
        let hour = self.hour + hours.max(0.0);
        self.day += (hour / 24.0) as u32;
        self.hour = hour.rem_euclid(24.0);
    }

    /// Combien d'heures du jeu durent tant de secondes, et l'inverse.
    pub fn hours_in(&self, seconds: f32) -> f32 {
        seconds * self.timescale / 3600.0
    }

    pub fn seconds_in(&self, hours: f32) -> f32 {
        hours * 3600.0 / self.timescale.max(1.0)
    }

    /// La météo en cours, pour ce qu'elle fait entendre.
    pub fn weather(&self) -> Option<&Weather> {
        self.weather.as_ref()
    }

    /// Le moment de la journée : 0 l'aube, 1 le jour, 2 le crépuscule, 3 la nuit.
    pub fn part_of_day(&self) -> usize {
        let (rise, set) = (self.climate.sunrise, self.climate.sunset);
        match self.hour {
            h if h < rise.0 || h >= set.1 => 3,
            h if h < rise.1 => 0,
            h if h < set.0 => 1,
            _ => 2,
        }
    }

    /// Avance l'horloge de `dt` secondes réelles.
    pub fn advance(&mut self, dt: f32) {
        if !self.running || dt <= 0.0 {
            return;
        }
        let hour = self.hour + dt * self.timescale / 3600.0;
        self.day += (hour / 24.0) as u32;
        self.hour = hour.rem_euclid(24.0);
    }

    /// Quelle phase de lune montrer, de 0 (nouvelle) à 7.
    ///
    /// Le climat dit combien de jours dure une phase ; les huit s'enchaînent à ce rythme, et le
    /// cycle complet du climat de la Mojave fait donc vingt-quatre jours.
    pub fn moon_phase(&self) -> usize {
        (self.day / self.climate.moon_phase_days.max(1)) as usize % MOON_PHASES.len()
    }

    // Chaque texture représente le milieu de sa phase. Conserver la fraction
    // de jour pour que la lumière ne saute pas au changement de disque à minuit.
    fn moon_fraction(&self) -> f32 {
        let span = self.climate.moon_phase_days.max(1);
        let elapsed = (self.day % span) as f32 + self.hour / 24.0;
        let phase = self.moon_phase() as f32 + elapsed / span as f32 - 0.5;
        let angle = phase * std::f32::consts::TAU / MOON_PHASES.len() as f32;
        0.5 - 0.5 * angle.cos()
    }

    /// Les textures que le ciel réclame : une par couche de nuages, dans l'ordre de dessin.
    pub fn cloud_textures(&self) -> [String; cloud_layer::COUNT] {
        let Some(weather) = self.weather.as_ref() else {
            return std::array::from_fn(|_| String::new());
        };
        std::array::from_fn(|layer| weather.clouds[layer].texture.clone())
    }

    /// L'heure courante, écrite comme le jeu l'écrit.
    pub fn clock(&self) -> String {
        clock(self.hour)
    }

    /// Les instants clefs de la journée, en heures, et le moment de la météo qui vaut à chacun.
    ///
    /// C'est ici que se joue la fidélité du cycle : le plugin ne donne que six instantanés et ne
    /// dit nulle part *quand* les appliquer. Les fenêtres de lever et de coucher du climat le
    /// disent — le jour est pleinement installé à la fin du lever, la nuit à la fin du coucher, et
    /// les couleurs d'aube et de crépuscule culminent au milieu de leur fenêtre.
    fn key_points(&self) -> [(f32, usize); 9] {
        let (rise_begin, rise_end) = self.climate.sunrise;
        let (set_begin, set_end) = self.climate.sunset;
        let middle = |a: f32, b: f32| (a + b) * 0.5;

        [
            (0.0, sky_time::MIDNIGHT),
            (rise_begin, sky_time::NIGHT),
            (middle(rise_begin, rise_end), sky_time::SUNRISE),
            (rise_end, sky_time::DAY),
            (12.0, sky_time::NOON),
            (set_begin, sky_time::DAY),
            (middle(set_begin, set_end), sky_time::SUNSET),
            (set_end, sky_time::NIGHT),
            (24.0, sky_time::MIDNIGHT),
        ]
    }

    /// Interpole une famille de couleurs à l'heure courante.
    fn blend(&self, weather: &Weather, family: usize) -> [f32; 3] {
        self.blend_with(|time| weather.color(family, time))
    }

    /// Idem pour la teinte d'une couche de nuages, qui suit exactement le même calendrier.
    fn blend_cloud(&self, weather: &Weather, layer: usize) -> [f32; 3] {
        self.blend_with(|time| weather.cloud_color(layer, time))
    }

    /// Part de la lumière du soir : 0 le jour, 1 la nuit.
    ///
    /// Les fenêtres habitées prennent la leur dans des régions dont la météo est à l'envers
    /// (`InvertedDaylightRegion`) : noire du lever au coucher, claire la nuit. Elles s'allument donc avec
    /// le reste du ciel, de 19 h à 20 h, et non quand le soleil a disparu.
    fn evening(&self) -> f32 {
        self.blend_with(|time| [f32::from(matches!(time, sky_time::NIGHT | sky_time::MIDNIGHT)); 3])[0]
    }

    /// La couleur du soleil, tant qu'il en reste.
    ///
    /// Le plugin n'a qu'une directionnelle, et ce qu'il y range la nuit est un clair de lune : de
    /// 19 h à 20 h, elle passe de l'orange (1,00 0,68 0,33) au blanc bleuté (0,65 0,75 0,82) alors que
    /// c'est encore le soleil qui éclaire. À 19 h 40 il était gris (0,74 0,73 0,70), et tout Primm avec
    /// lui. Le soleil garde donc sa couleur de lever ou de coucher jusqu'à disparaître.
    fn sunbeam(&self, weather: &Weather) -> [f32; 3] {
        let low = if self.hour < 12.0 { sky_time::SUNRISE } else { sky_time::SUNSET };
        self.blend_with(|time| {
            let time = if matches!(time, sky_time::NIGHT | sky_time::MIDNIGHT) { low } else { time };
            weather.color(sky_color::SUNLIGHT, time)
        })
    }

    /// Fond deux instantanés de la météo autour de l'heure courante.
    fn blend_with(&self, sample: impl Fn(usize) -> [f32; 3]) -> [f32; 3] {
        let keys = self.key_points();
        // Les points clefs sont croissants par construction ; on cherche le segment qui contient
        // l'heure courante. Le dernier segment se referme sur minuit, d'où les deux extrémités
        // à 0 h et à 24 h qui portent la même couleur.
        let segment = keys
            .windows(2)
            .find(|w| self.hour >= w[0].0 && self.hour <= w[1].0);
        let Some(&[(start, from), (end, to)]) = segment.map(|w| <&[_; 2]>::try_from(w).unwrap())
        else {
            return sample(sky_time::DAY);
        };

        let span = end - start;
        let t = if span > 1e-3 { (self.hour - start) / span } else { 0.0 };
        // Une courbe en S plutôt qu'une rampe : les couleurs du ciel ne changent pas à vitesse
        // constante, et une transition linéaire fait apparaître une cassure aux points clefs.
        let t = t * t * (3.0 - 2.0 * t);
        mix(sample(from), sample(to), t)
    }

    /// L'état de l'atmosphère à l'heure courante.
    pub fn atmosphere(&self) -> Atmosphere {
        let moon_direction = self.moon_direction();
        let Some(weather) = self.weather.as_ref() else {
            return Atmosphere {
                sun_direction: self.sun_direction(),
                moon_direction,
                moon_phase: self.moon_phase(),
                moon_fraction: self.moon_fraction(),
                ..Default::default()
            };
        };

        let sun_direction = self.sun_direction();
        let daylight = smoothstep(-0.12, 0.12, sun_direction[2]);

        // Le brouillard a deux réglages, un de jour et un de nuit ; on glisse de l'un à l'autre
        // avec la hauteur du soleil, comme le reste des couleurs.
        // Une météo de tempête n'en donne parfois qu'un, l'autre à zéro : `HVDustStorm` noyait tout à midi.
        let given = |fog: (f32, f32), other: (f32, f32)| if fog.1 > fog.0 { fog } else { other };
        let (night, day) = (given(weather.fog_night, weather.fog_day), given(weather.fog_day, weather.fog_night));
        let fog_range = (lerp(night.0, day.0, daylight), lerp(night.1, day.1, daylight));
        // Ni de couleur de ciel : le jeu le montre à travers la poussière, c'est-à-dire de sa couleur.
        let fog = self.blend(weather, sky_color::FOG);
        let sky = |family: usize| {
            let own = self.blend(weather, family);
            if daylight > 0.0 && own == [0.0; 3] { fog } else { own }
        };

        Atmosphere {
            sky_upper: sky(sky_color::SKY_UPPER),
            sky_lower: sky(sky_color::SKY_LOWER),
            horizon: self.blend(weather, sky_color::HORIZON),
            fog,
            ambient: self.blend(weather, sky_color::AMBIENT),
            sunlight: self.blend(weather, sky_color::SUNLIGHT),
            sunbeam: self.sunbeam(weather),
            sun_disc: self.blend(weather, sky_color::SUN),
            sun_direction,
            moon_direction,
            // La lune ne se voit que la nuit et au-dessus de l'horizon. Elle s'éteint sur la même
            // pente que les étoiles, sans quoi elle resterait seule accrochée à un ciel bleu.
            moon_visibility: (1.0 - smoothstep(-0.25, 0.02, sun_direction[2]))
                * smoothstep(-0.05, 0.06, moon_direction[2]),
            moon_phase: self.moon_phase(),
            moon_fraction: self.moon_fraction(),
            clouds: std::array::from_fn(|layer| CloudLayerState {
                color: self.blend_cloud(weather, layer),
                speed: weather.clouds[layer].speed,
            }),
            cover: cover_of(weather),
            lamps: self.evening(),
            city: city_glow(weather),
            // Les étoiles n'apparaissent qu'une fois le soleil bien sous l'horizon : les faire
            // surgir au moment exact du coucher les ferait clignoter dans le crépuscule.
            stars: 1.0 - smoothstep(-0.25, 0.02, sun_direction[2]),
            glare: weather.sun_glare,
            fog_range,
            // Le plugin donne un exposant de jour et un de nuit ; ils se relaient comme les
            // distances. Borné pour qu'un plugin fantaisiste ne fasse pas exploser la puissance.
            fog_power: lerp(weather.fog_power.1, weather.fog_power.0, daylight).clamp(0.05, 8.0),
            wind: self.wind(weather.wind_speed),
            // Dehors, l'exposition se déduit du ciel : rien à lui imposer.
            key: None,
            look: self.look,
        }
    }

    /// Le vent en cours : direction horizontale, puis amplitude en unités du jeu.
    ///
    /// La météo ne dit que la force. La direction, qui n'est nulle part dans les données, tourne
    /// avec l'horloge du jeu (voir [`WIND_TURN_HOURS`]) — c'est le seul repère qui avance déjà de
    /// lui-même, et qui s'arrête donc aussi quand on fige le temps pour une capture. Deux images
    /// prises à la même heure ont ainsi rigoureusement le même vent.
    fn wind(&self, speed: f32) -> [f32; 3] {
        let bearing = std::f32::consts::TAU * (self.day as f32 + self.hour / 24.0) / (WIND_TURN_HOURS / 24.0).max(1e-3);
        let (sin, cos) = bearing.sin_cos();
        let (calm, gale) = self.wind_range;
        [cos, sin, lerp(calm, gale, speed.clamp(0.0, 1.0))]
    }

    /// Direction **vers** le soleil à l'heure courante.
    ///
    /// Le soleil parcourt un demi-cercle entre le début du lever et la fin du coucher, puis
    /// continue sous l'horizon pendant la nuit : sa hauteur passe donc continûment par zéro aux
    /// deux instants que le climat désigne, ce qui fait tomber juste l'extinction de la lumière
    /// et l'apparition des étoiles.
    pub fn sun_direction(&self) -> [f32; 3] {
        self.arc_direction(self.hour)
    }

    /// Direction **vers** la lune.
    ///
    /// Elle suit la même trajectoire que le soleil, douze heures plus tard : elle se lève donc au
    /// coucher et se couche au lever. C'est ce que fait le jeu, dont la lune n'est qu'un panneau
    /// accroché en face du soleil et dont la phase est un simple changement de texture, sans lien
    /// avec sa position — l'astronomie voudrait que les deux soient liées, le moteur non.
    pub fn moon_direction(&self) -> [f32; 3] {
        self.arc_direction(self.hour + 12.0)
    }

    /// L'arc que soleil et lune parcourent, évalué à une heure quelconque.
    fn arc_direction(&self, hour: f32) -> [f32; 3] {
        let hour = hour.rem_euclid(24.0);
        let (rise, set) = (self.climate.sunrise.0, self.climate.sunset.1);
        let day_length = (set - rise).max(1e-3);

        // Angle depuis le lever : 0 à l'est, PI au couchant, puis la nuit boucle jusqu'à 2*PI.
        let angle = if hour >= rise && hour <= set {
            std::f32::consts::PI * (hour - rise) / day_length
        } else {
            let night_length = (24.0 - day_length).max(1e-3);
            let since_set = (hour - set).rem_euclid(24.0);
            std::f32::consts::PI * (1.0 + since_set / night_length)
        };

        let (sin, cos) = angle.sin_cos();
        // Le soleil se lève à l'est (+X) et se couche à l'ouest (-X) ; l'inclinaison le fait
        // passer au sud du zénith plutôt que dessus.
        let (tilt_sin, tilt_cos) = SUN_TILT.sin_cos();
        normalize([cos, -sin * tilt_sin, sin * tilt_cos])
    }
}

/// Formate une heure décimale comme le jeu l'affiche.
/// Ce que la météo couvre de ciel. Le jeu ne le chiffre nulle part : il choisit ses images, et leur
/// nom le dit. Vingt et une des trente-neuf météos de la Mojave prennent `NVCloudlight`, le voile clair.
pub fn cover_of(weather: &Weather) -> f32 {
    let cover = |path: &str| {
        let name = path.rsplit(['\\', '/']).next().unwrap_or_default().to_ascii_lowercase();
        match name.as_str() {
            "" | "alpha.dds" => 0.0,
            _ if name.contains("starfield") => 0.0,
            _ if name.contains("overcast") => 0.86,
            _ if name.contains("cloudy") => 0.62,
            _ if name.contains("uppersky") => 0.50,
            _ => 0.46,
        }
    };
    weather.clouds.iter().map(|layer| cover(&layer.texture)).fold(0.0, f32::max)
}

fn clock(hour: f32) -> String {
    let total = (hour.rem_euclid(24.0) * 60.0).round() as i32;
    format!("{:02}h{:02}", (total / 60) % 24, total % 60)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| lerp(a[i], b[i], t))
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if length < 1e-6 {
        return [0.0, 0.0, 1.0];
    }
    std::array::from_fn(|i| v[i] / length)
}

/// Ce que la brume de nuit renvoie des lumières d'une ville.
///
/// L'ambiance ne départage rien : le Strip (119 104 155) en a moins que le désert (172 170 215). La
/// couleur du brouillard, si : 13 11 17 dans tout le Mojave, 34 29 44 à Freeside, 55 54 73 sur le Strip.
fn city_glow(weather: &Weather) -> f32 {
    let [r, g, b] = weather.color(sky_color::FOG, sky_time::NIGHT);
    smoothstep(0.06, 0.21, 0.2126 * r + 0.7152 * g + 0.0722 * b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::esm::WeatherChance;

    /// Un ciel dont la météo donne une couleur reconnaissable par moment, pour suivre à la trace
    /// ce que l'interpolation produit.
    fn test_sky() -> Sky {
        let mut colors = [[[0.0f32; 3]; sky_time::COUNT]; sky_color::FAMILIES];
        for family in colors.iter_mut() {
            family[sky_time::SUNRISE] = [1.0, 0.0, 0.0];
            family[sky_time::DAY] = [0.0, 1.0, 0.0];
            family[sky_time::SUNSET] = [0.0, 0.0, 1.0];
            family[sky_time::NIGHT] = [0.1, 0.1, 0.1];
            family[sky_time::NOON] = [1.0, 1.0, 0.0];
            // Minuit reste noir : c'est le cas de presque toutes les météos du jeu, et c'est
            // justement le repli qu'on veut voir marcher.
        }

        Sky {
            climate: Climate {
                editor_id: "Test".into(),
                weathers: vec![WeatherChance { weather: 1, chance: 100, global: 0 }],
                ..Climate::default()
            },
            look: None,
            weather: Some(Weather {
                editor_id: "TestClair".into(),
                time_used: std::array::from_fn(|t| t != sky_time::MIDNIGHT),
                colors,
                fog_day: (1000.0, 50_000.0),
                fog_night: (200.0, 10_000.0),
                fog_power: (1.0, 1.0),
                sun_glare: 0.5,
                wind_speed: 0.5,
                class: 1,
                sounds: Vec::new(),
                clouds: Default::default(),
            }),
            wind_range: (DEFAULT_WIND_MIN, DEFAULT_WIND_MAX),
            hour: 12.0,
            day: 0,
            timescale: 30.0,
            running: true,
        }
    }

    #[test]
    fn moonlight_tracks_the_disk_without_jumping_at_midnight() {
        let mut sky = test_sky();
        sky.climate.moon_phase_days = 3;
        for (day, phase, light) in [(1, 0, 0.), (7, 2, 0.5), (13, 4, 1.), (19, 6, 0.5)] {
            sky.set_day(day);
            let scene = sky.atmosphere();
            assert_eq!(scene.moon_phase, phase);
            assert!((scene.moon_fraction - light).abs() < 1e-5);
        }
        for day in (3..=24).step_by(3) {
            sky.set_day(day - 1);
            sky.set_hour(23.999);
            let before = sky.moon_fraction();
            sky.set_day(day);
            sky.set_hour(0.);
            assert!((sky.moon_fraction() - before).abs() < 1e-5);
        }
    }

    /// Les enseignes s'allument de 19 h à 20 h, et la brume de nuit dit si l'on est en ville.
    #[test]
    fn signs_light_up_at_dusk_and_only_a_city_glows() {
        let mut sky = test_sky();
        let mut lamps = |hour| {
            sky.set_hour(hour);
            sky.atmosphere().lamps
        };
        assert_eq!([lamps(12.0), lamps(18.5), lamps(20.0), lamps(23.0), lamps(2.0)], [0.0, 0.0, 1.0, 1.0, 1.0]);
        assert!((lamps(19.5) - 0.5).abs() < 1e-3);

        let mut weather = test_sky().weather.unwrap();
        let mut city = |rgb: [f32; 3]| {
            weather.colors[sky_color::FOG][sky_time::NIGHT] = rgb.map(|c| c / 255.0);
            city_glow(&weather)
        };
        let [desert, freeside, strip] = [city([13., 11., 17.]), city([34., 29., 44.]), city([55., 54., 73.])];
        assert!(desert == 0.0 && (0.1..0.6).contains(&freeside) && strip > 0.95, "{desert} {freeside} {strip}");
    }

    #[test]
    fn midday_uses_the_noon_colour() {
        let mut sky = test_sky();
        sky.set_hour(12.0);
        assert_eq!(sky.atmosphere().sky_upper, [1.0, 1.0, 0.0]);
    }

    #[test]
    fn the_middle_of_the_sunrise_window_uses_the_sunrise_colour() {
        let mut sky = test_sky();
        sky.set_hour(7.0);
        assert_eq!(sky.atmosphere().sky_upper, [1.0, 0.0, 0.0]);
    }

    /// Le repli qui compte : les météos du jeu laissent minuit à zéro, et sans repli le ciel
    /// deviendrait noir en pleine nuit au lieu de garder sa couleur nocturne.
    #[test]
    fn a_black_midnight_falls_back_to_the_night_colour() {
        let mut sky = test_sky();
        sky.set_hour(0.0);
        assert_eq!(sky.atmosphere().sky_upper, [0.1, 0.1, 0.1]);
    }

    #[test]
    fn colours_move_continuously_across_a_key_point() {
        let mut sky = test_sky();
        sky.set_hour(7.99);
        let before = sky.atmosphere().sky_upper;
        sky.set_hour(8.01);
        let after = sky.atmosphere().sky_upper;
        for axis in 0..3 {
            assert!(
                (before[axis] - after[axis]).abs() < 0.05,
                "cassure à la fin du lever sur l'axe {axis} : {before:?} puis {after:?}"
            );
        }
    }

    /// La hauteur du soleil doit passer par zéro exactement aux heures que déclare le climat :
    /// c'est ce qui synchronise l'extinction de la lumière avec le basculement des couleurs.
    #[test]
    fn the_sun_crosses_the_horizon_at_the_declared_hours() {
        let mut sky = test_sky();
        for hour in [6.0, 20.0] {
            sky.set_hour(hour);
            assert!(
                sky.sun_direction()[2].abs() < 1e-3,
                "à {hour}h le soleil devrait raser l'horizon"
            );
        }
    }

    #[test]
    fn the_sun_is_highest_in_the_middle_of_the_day() {
        let mut sky = test_sky();
        sky.set_hour(13.0);
        let noon = sky.sun_direction()[2];
        sky.set_hour(9.0);
        assert!(noon > sky.sun_direction()[2], "le soleil doit culminer au milieu du jour");
        sky.set_hour(2.0);
        assert!(sky.sun_direction()[2] < 0.0, "à deux heures du matin il est sous l'horizon");
    }

    #[test]
    fn the_sun_rises_east_and_sets_west() {
        let mut sky = test_sky();
        sky.set_hour(6.5);
        assert!(sky.sun_direction()[0] > 0.0, "le matin, le soleil est à l'est");
        sky.set_hour(19.5);
        assert!(sky.sun_direction()[0] < 0.0, "le soir, il est à l'ouest");
    }

    #[test]
    fn stars_come_out_at_night_and_not_at_noon() {
        let mut sky = test_sky();
        sky.set_hour(12.0);
        assert_eq!(sky.atmosphere().stars, 0.0);
        sky.set_hour(0.0);
        assert_eq!(sky.atmosphere().stars, 1.0);
    }

    /// Le brouillard suit le soleil : celui de nuit est bien plus court dans cette météo de test.
    #[test]
    fn fog_switches_between_its_day_and_night_settings() {
        let mut sky = test_sky();
        sky.set_hour(12.0);
        assert_eq!(sky.atmosphere().fog_range, (1000.0, 50_000.0));
        sky.set_hour(0.0);
        assert_eq!(sky.atmosphere().fog_range, (200.0, 10_000.0));
    }

    #[test]
    fn the_clock_advances_with_the_timescale() {
        let mut sky = test_sky();
        sky.set_hour(0.0);
        // Trente fois plus vite : deux minutes réelles font une heure de jeu.
        sky.advance(120.0);
        assert!((sky.hour - 1.0).abs() < 1e-3, "obtenu {}", sky.hour);
    }

    #[test]
    fn the_clock_wraps_around_midnight() {
        let mut sky = test_sky();
        sky.set_hour(23.5);
        sky.advance(3600.0 / 30.0); // une heure de jeu
        assert!(sky.hour < 1.0, "obtenu {}", sky.hour);
    }

    #[test]
    fn a_stopped_clock_does_not_move() {
        let mut sky = test_sky();
        sky.set_hour(9.0);
        sky.running = false;
        sky.advance(600.0);
        assert_eq!(sky.hour, 9.0);
    }

    #[test]
    fn the_clock_is_written_the_way_the_game_writes_it() {
        assert_eq!(clock(0.0), "00h00");
        assert_eq!(clock(9.5), "09h30");
        assert_eq!(clock(23.99), "23h59");
    }

    /// Sans météo, le ciel doit rester dessinable : le mode démo n'ouvre aucun plugin.
    #[test]
    fn a_sky_without_weather_still_produces_colours() {
        let sky = Sky::default();
        let atmosphere = sky.atmosphere();
        assert!(atmosphere.sky_upper.iter().any(|&c| c > 0.0));
        assert!(atmosphere.sun_direction[2] > 0.0, "à 9 h le soleil est levé");
    }
}
