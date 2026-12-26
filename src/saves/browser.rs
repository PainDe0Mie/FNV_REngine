use super::*;
use crate::render::ui::{Align, Color, FontId, Rect};
use winit::keyboard::KeyCode;
const PREVIEW: &str = "<save-preview>";
const PER_PAGE: usize = 7;

struct Slot {
    path: PathBuf,
    info: Info,
    modified: SystemTime,
    fos: bool,
}

/// Steam range le profil Windows de New Vegas (22380) dans la bibliothèque
/// du jeu. Seul le navigateur lit ces .fos, les .reng restent chez le joueur.
#[cfg(target_os = "linux")]
fn proton_saves(data: &Path, native: &Path) -> Option<PathBuf> {
    fn library(data: &Path) -> Option<PathBuf> {
        let game = data.parent()?;
        if !data.file_name()?.eq_ignore_ascii_case("Data")
            || !game.ends_with("steamapps/common/Fallout New Vegas")
        {
            return None;
        }
        Some(game.parent()?.parent()?.to_owned())
    }
    // Un lien Data peut pointer vers un autre disque. Conserver d'abord le
    // chemin choisi dans Steam, puis essayer la cible pour les liens entrants.
    if !data.is_dir() {
        return None;
    }
    let absolute = std::path::absolute(data).ok()?;
    let apps = library(&absolute)
        .or_else(|| {
            // Pour ../Data, résoudre le dossier du jeu sans suivre le lien Data.
            let game = absolute.parent()?.canonicalize().ok()?;
            library(&game.join(absolute.file_name()?))
        })
        .or_else(|| library(&absolute.canonicalize().ok()?))?;
    let user = apps.join("compatdata/22380/pfx/drive_c/users/steamuser");
    let dir = ["Documents", "My Documents"]
        .into_iter()
        .map(|name| user.join(name).join("My Games/FalloutNV/Saves"))
        .find(|dir| dir.is_dir())?
        .canonicalize()
        .ok()?;
    // Proton relie parfois Documents au vrai dossier de l'utilisateur.
    (native.canonicalize().ok().as_ref() != Some(&dir)).then_some(dir)
}

fn slots(config: &crate::Options) -> Vec<Slot> {
    let mut list = vec![];
    let opts = &config.saves;
    let native = opts.dir();
    #[cfg(target_os = "linux")]
    let proton = if opts.dir.is_none() {
        proton_saves(&config.data_path, &native)
    } else {
        None
    };
    let sources = [(native, "fos"), (opts.local(), "reng")];
    #[cfg(target_os = "linux")]
    let sources = sources.into_iter().chain(proton.map(|dir| (dir, "fos")));
    for (dir, ext) in sources {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case(ext))
            {
                continue;
            }
            let Ok(file) = File::open(&path) else {
                continue;
            };
            let Ok(meta) = file.metadata() else { continue };
            if !meta.is_file() || meta.len() > MAX_FILE as u64 {
                continue;
            }
            let mut prefix = vec![];
            if file.take(16384).read_to_end(&mut prefix).is_err() {
                continue;
            }
            let info = if ext == "fos" {
                fos::info(&prefix).ok()
            } else {
                preview_info(&prefix)
            };
            if let Some(info) = info {
                list.push(Slot {
                    path,
                    info,
                    modified: meta.modified().unwrap_or(UNIX_EPOCH),
                    fos: ext == "fos",
                });
            }
        }
    }
    // FAT et certains partages donnent la même date à plusieurs passages de porte.
    list.sort_by(|a, b| b.modified.cmp(&a.modified)
        .then_with(|| b.info.auto.cmp(&a.info.auto))
        .then_with(|| a.path.cmp(&b.path)));
    list
}

pub(super) struct Browser {
    slots: Vec<Slot>,
    index: usize,
    hot: Vec<(Rect, usize)>,
    shown: Option<usize>,
}
impl Browser {
    fn preview(&self) -> Result<RgbImage> {
        let slot = &self.slots[self.index];
        let mut b = vec![];
        File::open(&slot.path)
            .map_err(err)?
            .take(4 * 1024 * 1024)
            .read_to_end(&mut b)
            .map_err(err)?;
        if slot.fos {
            return fos::thumbnail(&b);
        }
        let mut r = b.strip_prefix(MAGIC).ok_or("aperçu absent")?;
        take_block(&mut r, 8192)?;
        RgbImage::from_raw(
            THUMB.0,
            THUMB.1,
            take_block(&mut r, 384 * 216 * 3)?.to_vec(),
        )
        .ok_or("aperçu invalide".into())
    }

    fn draw(
        &mut self,
        renderer: &mut crate::Renderer,
        list: &mut ui::DrawList,
        c: Color,
        w: f32,
        h: f32,
    ) {
        if self.shown != Some(self.index) {
            let image = self.preview().unwrap_or_else(|_| RgbImage::new(1, 1));
            let rgba = image::DynamicImage::ImageRgb8(image).into_rgba8();
            renderer.set_streamed_image(PREVIEW, rgba.as_raw(), rgba.width(), rgba.height());
            self.shown = Some(self.index);
        }
        let width = (w - 60.).clamp(360., 1320.);
        let x = (w - width) * 0.5;
        let left = width * 0.54;
        let right = x + left + 28.;
        let rw = width - left - 56.;
        list.rect(Rect::new(0., 0., w, h), Color::BLACK.alpha(0.86));
        list.rect(
            Rect::new(x, 110., width, 740.),
            Color::rgb8(6, 14, 12).alpha(0.94),
        );
        list.rect(Rect::new(x, 110., width, 3.), c);
        list.text(
            Rect::new(x + 28., 132., width - 56., 54.),
            "Charger une partie",
            FontId(1),
            c,
            Align::Left,
        );
        list.text(
            Rect::new(x, 134., width - 28., 50.),
            format!("{} / {}", self.index + 1, self.slots.len()),
            FontId(2),
            c,
            Align::Right,
        );
        self.hot.clear();
        let start = self.index / PER_PAGE * PER_PAGE;
        for (i, s) in self.slots.iter().enumerate().skip(start).take(PER_PAGE) {
            let y = 203. + (i - start) as f32 * 76.;
            let rect = Rect::new(x + 22., y, left - 26., 70.);
            self.hot.push((rect, i));
            let selected = i == self.index;
            let ink = if selected { Color::BLACK } else { c };
            list.rect(rect, c.alpha(if selected { 0.95 } else { 0.06 }));
            list.set_clip(Some(rect));
            let kind = if s.fos {
                "FOS"
            } else if s.path.ends_with(QUICK) {
                "Rapide"
            } else if automatic::managed(&s.path, &s.info) {
                "Auto"
            } else {
                "REngine"
            };
            list.text(
                Rect::new(x + 36., y + 1., left - 56., 35.),
                format!("[{kind}]  {}   Niv. {}", s.info.name, s.info.level),
                FontId(2),
                ink,
                Align::Left,
            );
            list.text(
                Rect::new(x + 36., y + 33., left - 56., 35.),
                format!("{}   {}", s.info.time, s.info.location),
                FontId(2),
                ink,
                Align::Left,
            );
            list.set_clip(None);
        }
        let s = &self.slots[self.index];
        list.image(
            Rect::new(right, 203., rw, rw * 9. / 16.),
            PREVIEW,
            Color::WHITE,
        );
        let y = 221. + rw * 9. / 16.;
        list.set_clip(Some(Rect::new(right, y, rw, 209.)));
        list.push(ui::Command::Text {
            rect: Rect::new(right, y, rw, 93.),
            text: s
                .path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            font: FontId(2),
            color: Color::WHITE,
            align: Align::Left,
            wrap: true,
            scale: 0.9,
        });
        let note = if s.fos {
            "Fallout New Vegas • import partiel. Le fichier d'origine reste intact."
        } else {
            "Sauvegarde REngine"
        };
        list.push(ui::Command::Text {
            rect: Rect::new(right, y + 96., rw, 110.),
            text: note.into(),
            font: FontId(2),
            color: c,
            align: Align::Left,
            wrap: true,
            scale: 0.9,
        });
        list.set_clip(None);
        list.rect(Rect::new(x + 26., 760., width - 52., 2.), c.dim(0.6));
        list.text(
            Rect::new(x + 28., 780., width - 56., 48.),
            "[Entrée / clic]  Valider       [Molette]  Parcourir       [Échap]  Retour",
            FontId(2),
            c,
            Align::Left,
        );
    }
}
impl Session {
    pub(crate) fn browsing(&self) -> bool {
        self.browser.is_some()
    }
    pub(crate) fn navigate(&mut self, delta: i32) {
        if let Some(b) = &mut self.browser {
            b.index = (b.index as i32 + delta).rem_euclid(b.slots.len() as i32) as usize
        }
    }
    pub(crate) fn hover(&mut self, point: [f32; 2]) -> bool {
        if let Some(b) = &mut self.browser
            && let Some((_, i)) = b.hot.iter().find(|(rect, _)| rect.contains(point))
        {
            b.index = *i;
            return true;
        }
        false
    }
    pub(crate) fn overlay(
        &mut self,
        renderer: &mut crate::Renderer,
        list: &mut ui::DrawList,
        c: Color,
    ) {
        let [w, h] = ui::canvas_size(renderer.size.width, renderer.size.height);
        if let Some(b) = &mut self.browser {
            b.draw(renderer, list, c, w, h)
        }
        if let Some((msg, at)) = &self.message
            && at.elapsed().as_secs() < 5
        {
            list.rect(Rect::new(0., 24., w, 56.), Color::BLACK.alpha(0.85));
            list.text(Rect::new(0., 32., w, 44.), msg, FontId(2), c, Align::Center);
        }
    }
}
impl App {
    pub(crate) fn check_saves(&mut self) {
        self.menu.has_saves = !slots(&self.opts).is_empty();
    }
    pub(crate) fn browse(&mut self) {
        let slots = slots(&self.opts);
        if slots.is_empty() {
            self.save_notice("Aucune sauvegarde compatible.".into());
            return;
        }
        self.show_saves(slots);
    }
    fn show_saves(&mut self, slots: Vec<Slot>) {
        self.saves.browser = Some(Browser {
            slots,
            index: 0,
            hot: vec![],
            shown: None,
        });
    }
    pub(crate) fn continue_game(&mut self) {
        let mut list = slots(&self.opts).into_iter();
        let Some(first) = list.next() else {
            self.save_notice("Aucune sauvegarde.".into());
            return;
        };
        let Err(error) = self.try_load(&first.path) else { return };
        // Le navigateur lit les aperçus seulement. Si le dernier état est devenu
        // illisible, vérifier les autres autos avant de proposer une reprise.
        // Le joueur choisit lui-même, y compris après une mort.
        if automatic::managed(&first.path, &first.info) {
            let backups: Vec<_> = list
                .filter(|slot| automatic::managed(&slot.path, &slot.info))
                .filter(|slot| self.read_save(&slot.path).is_ok())
                .collect();
            if !backups.is_empty() {
                self.console.print(format!("Chargement impossible : {error}"));
                self.show_saves(backups);
                self.save_notice("Dernière auto indisponible. Choisissez une sauvegarde de secours.".into());
                return;
            }
        }
        self.save_notice(format!("Chargement impossible : {error}"));
    }
    pub(crate) fn browser_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::ArrowUp | KeyCode::KeyW => self.saves.navigate(-1),
            KeyCode::ArrowDown | KeyCode::KeyS => self.saves.navigate(1),
            KeyCode::PageUp => self.saves.navigate(-(PER_PAGE as i32)),
            KeyCode::PageDown => self.saves.navigate(PER_PAGE as i32),
            KeyCode::Escape => self.saves.browser = None,
            KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space => {
                let Some(b) = self.saves.browser.take() else {
                    return;
                };
                self.request_load(&b.slots[b.index].path)
            }
            _ => {}
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn proton_saves_follow_the_selected_library_without_duplicates() -> std::io::Result<()> {
        let id = std::thread::current().id();
        let root = std::env::temp_dir().join(format!("fnv-proton-{}-{id:?}", std::process::id()));
        fs::create_dir(&root)?;
        let native = root.join("Saves");
        let apps = root.join("steamapps");
        let data = apps.join("common/Fallout New Vegas/Data");
        let saves = apps.join("compatdata/22380/pfx/drive_c/users/steamuser")
            .join("Documents/My Games/FalloutNV/Saves");
        fs::create_dir_all(&data)?;
        assert!(proton_saves(&data, &native).is_none());
        fs::create_dir_all(&saves)?;
        assert_eq!(proton_saves(&data, &native), Some(saves.canonicalize()?));
        assert!(proton_saves(&apps, &native).is_none());
        let outside = root.join("copie");
        fs::rename(&data, &outside)?;
        let data = data.with_file_name("data");
        std::os::unix::fs::symlink(&outside, &data)?;
        assert_eq!(proton_saves(&data, &native), Some(saves.canonicalize()?));
        let subdir = data.with_file_name("Saves");
        fs::create_dir(&subdir)?;
        assert_eq!(proton_saves(&subdir.join("../data"), &native), Some(saves.canonicalize()?));
        std::os::unix::fs::symlink(&saves, &native)?;
        assert!(proton_saves(&data, &native).is_none());
        fs::remove_dir_all(root)
    }
}
