//! Vérifier la navigation en mémoire, puis les cibles du XML installé à la demande.

use super::*;
use crate::game::menu::{Character, Menu, Screen};
use crate::game::tile::Library;
use crate::render::ui::DrawList;

#[test]
fn audio_screen_is_modal_and_keeps_the_installations_defaults() {
    let mut state = Options::default();
    state.volumes.defaults.music = 0.73;
    state.input(Input::Open);
    state.input(Input::Adjust(-1));
    assert_eq!(state.volumes.current.master, 1.0);
    state.input(Input::Select);
    state.input(Input::Move(-1));
    state.input(Input::Adjust(-50));
    assert_eq!(state.volumes.current.footsteps, 0.0);
    state.input(Input::Move(1));
    state.input(Input::Adjust(-1));
    assert_eq!(state.volumes.current.master, 0.95);
    state.input(Input::Defaults);
    assert_eq!(state.volumes.current.music, 0.73);
    assert_eq!(state.volumes.current, state.volumes.defaults);
    state.input(Input::Back);
    assert!(state.active() && !state.editing());
    state.input(Input::Back);
    assert!(!state.active());
}

#[test]
fn pad_sliders_and_trigger_choice_reset_together() {
    let mut state = Options { has_choices: true, ..Default::default() };
    state.open(Controls);
    state.input(Input::Set(2, 0));
    state.input(Input::Set(3, TICKS));
    state.input(Input::Set(4, 0));
    state.input(Input::Move(1));
    state.input(Input::Select);
    let pad = state.controls.current.pad;
    assert_eq!((pad.speed, pad.dead_zone, pad.rumble, pad.adaptive), (0., 0.5, 0., true));
    assert_eq!((state.ticks(0), state.ticks(2), state.ticks(3), state.ticks(4)), (10, 0, 20, 0));
    state.input(Input::Defaults);
    assert_eq!(state.controls.current, state.controls.defaults);
}

#[test]
fn the_controller_layout_stops_at_arrows_cycles_on_select_and_resets() {
    let mut state = Options { has_choices: true, ..Default::default() };
    state.open(Controls);
    state.input(Input::Move(-1));
    state.input(Input::Select);
    assert!(state.controls.current.pad.toggle_aim);
    state.input(Input::Move(-1));
    state.input(Input::Adjust(-1));
    for layout in controls::Layout::ALL {
        assert_eq!(state.controls.current.pad.layout, layout);
        state.input(Input::Adjust(1));
    }
    assert_eq!(state.controls.current.pad.layout, controls::Layout::Southpaw);
    state.input(Input::Select);
    assert_eq!(state.controls.current.pad.layout, controls::Layout::Vegas);
    state.input(Input::Select);
    state.input(Input::Defaults);
    assert_eq!(state.controls.current, state.controls.defaults);
}

#[test]
fn controls_keep_their_selection_and_reset_only_the_current_page() {
    let mut state = Options { has_choices: true, ..Default::default() };
    state.controls.defaults.invert_y = true;
    state.volumes.current.music = 0.4;
    state.input(Input::Open);
    state.input(Input::Move(1));
    state.input(Input::Select);
    assert!(state.page == Edit(Controls));
    state.input(Input::Adjust(5));
    state.input(Input::Move(1));
    state.input(Input::Select);
    assert_eq!(state.controls.current.motion(2.0, 3.0), (4.0, -6.0));
    state.input(Input::Adjust(-1));
    state.input(Input::Adjust(-1));
    assert_eq!(state.controls.current.motion(2.0, 3.0), (4.0, 6.0));
    state.input(Input::Back);
    assert_eq!(state.selected, 1);
    state.input(Input::Select);
    assert_eq!(state.ticks(0), 15);
    state.input(Input::Defaults);
    assert_eq!(state.controls.current, state.controls.defaults);
    assert_eq!(state.volumes.current.music, 0.4);
    state.input(Input::Back);
    state.input(Input::Move(-1));
    state.input(Input::Select);
    state.input(Input::Defaults);
    assert_eq!(state.volumes.current, state.volumes.defaults);
    assert!(state.controls.current.invert_y);
}

#[test]
fn display_keeps_custom_limits_and_resets_only_its_own_values() {
    let mut state = Options { has_choices: true, ..Default::default() };
    state.high_res.installed = 3;
    state.display.defaults.limit = 72;
    state.display.current.limit = 58;
    state.controls.current.invert_y = true;
    state.volumes.current.music = 0.2;
    state.input(Input::Open);
    state.input(Input::Move(2));
    state.input(Input::Select);
    assert!(state.page == Edit(Display));
    state.input(Input::Move(1));
    state.input(Input::Select);
    assert!(state.page == Edit(Section::Screen));
    state.input(Input::Adjust(-1));
    state.input(Input::Adjust(-1));
    assert!(!state.display.current.vsync);
    state.input(Input::Move(1));
    assert_eq!(state.display.current.limit, 58);
    state.input(Input::Adjust(1));
    assert_eq!(state.display.current.limit, 60);
    state.display.current.limit = 360;
    state.input(Input::Adjust(1));
    assert_eq!(state.display.current.limit, 360);
    state.input(Input::Select);
    assert_eq!(state.display.current.limit, 0);
    state.input(Input::Move(1));
    state.input(Input::Adjust(-1));
    assert_eq!(state.display.current.scale.percent(), 85);
    state.input(Input::Select);
    assert_eq!(state.display.current.scale.percent(), 100);
    state.input(Input::Select);
    assert_eq!(state.display.current.scale.percent(), 50);
    state.input(Input::Move(1));
    state.input(Input::Select);
    assert_eq!(state.display.current.scale.upscaler(), Upscaler::Fsr1);
    assert_eq!(state.display.current.scale.percent(), 50);
    state.input(Input::Back);
    state.input(Input::Move(1));
    state.input(Input::Select);
    assert!(state.page == Edit(Detail));
    for (direction, expected) in [(1, 2), (1, 3), (1, 3), (-1, 2), (-1, 1), (-1, 0), (-1, 0), (1, 1)] {
        state.input(Input::Adjust(direction));
        assert_eq!(state.display.current.texture_level(), expected);
        assert_eq!(state.display.current.scale.percent(), 50);
        assert_eq!(state.display.current.scale.upscaler(), Upscaler::Fsr1);
    }
    state.input(Input::Back);
    assert!(state.page == Edit(Display));
    assert_eq!(state.selected, 2);
    state.input(Input::Defaults);
    assert_eq!(state.display.current, state.display.defaults);
    assert!(state.controls.current.invert_y);
    assert_eq!(state.volumes.current.music, 0.2);
    state.input(Input::Back);
    assert_eq!(state.selected, Section::Display as usize);
}

#[test]
fn smart_animations_have_their_own_page_and_default() {
    let mut state = Options { has_choices: true, ..Default::default() };
    assert!(state.display.current.lively, "allumées par défaut");
    assert!(state.open(Gameplay));
    state.input(Input::Adjust(-1));
    assert!(!state.display.current.lively);
    // « Affichage » ne remet que ses propres lignes.
    assert!(state.open(Display));
    state.input(Input::Defaults);
    assert!(!state.display.current.lively);
    assert!(state.open(Gameplay));
    state.input(Input::Defaults);
    assert!(state.display.current.lively);
    // Chaque effet se règle à part, et la page remet les siens.
    for step in [1, 1, 1] {
        state.input(Input::Move(1));
        state.input(Input::Adjust(step));
    }
    state.input(Input::Move(1));
    state.input(Input::Adjust(-1));
    let set = state.display.current;
    assert_eq!((set.weapon_motion, set.body_motion, set.hit_motion, set.feet), (3, 3, 3, false));
    state.input(Input::Defaults);
    assert_eq!(state.display.current, state.display.defaults);
}

#[test]
fn hardcore_belongs_to_the_game_in_progress() {
    let row = Gameplay.rows().iter().position(|f| matches!(f, Field::Hardcore)).unwrap() as i32;
    let mut state = Options { has_choices: true, ..Default::default() };
    state.open(Gameplay);
    state.input(Input::Move(row));
    state.input(Input::Select);
    assert_eq!(state.hardcore, None, "aucune partie en cours");
    state.hardcore = Some(false);
    state.input(Input::Select);
    assert_eq!(state.hardcore, Some(true));
    state.input(Input::Defaults);
    assert_eq!(state.hardcore, Some(true), "les réglages par défaut n'y touchent pas");
}

#[test]
fn gameplay_sets_dismemberment_independently_of_animation_quality() {
    use crate::game::display::Dismemberment::*;
    let mut state = Options { has_choices: true, ..Default::default() };
    assert!(state.open(Gameplay));
    state.input(Input::Adjust(-1));
    for _ in 1..Gameplay.rows().len() {
        state.input(Input::Move(1));
    }
    assert_eq!(state.display.current.dismemberment, ByWeapon);
    state.input(Input::Adjust(-1));
    assert_eq!(state.display.current.dismemberment, Off);
    state.input(Input::Adjust(1));
    state.input(Input::Adjust(1));
    assert_eq!(state.display.current.dismemberment, AllWeapons);
    assert!(!state.display.current.lively);
    assert!(state.open(Display));
    // Un profil graphique ne change pas la règle des armes.
    for _ in crate::game::display::Preset::ALL {
        state.input(Input::Select);
        assert_eq!(state.display.current.dismemberment, AllWeapons);
    }
    state.input(Input::Defaults);
    assert_eq!(state.display.current.dismemberment, AllWeapons);
    assert!(state.open(Gameplay));
    state.input(Input::Defaults);
    assert_eq!(state.display.current.dismemberment, ByWeapon);
}

#[test]
fn grass_has_its_own_page_and_default() {
    let mut state = Options { has_choices: true, ..Default::default() };
    assert_eq!(state.display.current.grass, 2, "dense par défaut");
    assert!(state.open(Distance));
    for (step, expected) in [(1, 2), (-1, 1), (-1, 0), (-1, 0)] {
        state.input(Input::Adjust(step));
        assert_eq!(state.display.current.grass, expected);
    }
    // Le retour aux valeurs d'écran ne change rien au paysage.
    assert!(state.open(Section::Screen));
    state.input(Input::Defaults);
    assert_eq!(state.display.current.grass, 0);
    assert!(state.open(Distance));
    state.input(Input::Defaults);
    assert_eq!(state.display.current.grass, 2);
}

#[test]
fn a_preset_and_a_custom_light_are_saved_together_on_leaving_display() {
    use crate::game::display::{Display, Preset};
    use crate::formats::ini::Ini;
    use std::{fs, time::SystemTime};

    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("rengine-graphics-{}-{stamp}.ini", std::process::id()));
    let original = "[Display]\r\niFPSLimit=72\r\niTextureMemoryMiB=1536\r\niExposurePercent=125\r\n; mon écran\r\n";
    fs::write(&path, original).unwrap();
    let read = || Profile::<Display>::from_path(&Ini::default(), Some(path.clone()));
    let mut app = crate::App::new(crate::Options::default());
    app.menu.options.display = read();
    app.menu.options.has_choices = true;
    assert!(app.menu.options.open(Section::Display));
    app.option_input(Input::Adjust(-1));
    assert_eq!(app.menu.options.display.current.preset(), Some(Preset::Ultra));
    app.option_input(Input::Move(3));
    app.option_input(Input::Select);
    app.option_input(Input::Adjust(-1));
    let chosen = app.menu.options.display.current;
    assert_eq!(chosen.effects.shadows, 2048);
    assert_eq!(chosen.preset(), None);
    assert_eq!((chosen.limit, chosen.texture_memory, chosen.effects.exposure), (72, 1536, 125));
    assert!(app.menu.options.take_order().is_none());
    app.option_input(Input::Back);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    app.option_input(Input::Back);
    assert_eq!(read().current, chosen);
    assert!(fs::read_to_string(&path).unwrap().contains("; mon écran\r\n"));
    fs::remove_file(path).unwrap();
}

#[test]
fn defaults_clear_a_launch_override_even_if_the_file_already_has_the_default() {
    let mut app = crate::App::new(crate::Options::default());
    app.menu.options.has_choices = true;
    for page in [Detail, Display] {
        app.opts.models = Some(3);
        assert!(app.menu.options.open(Light));
        app.option_input(Input::Defaults);
        assert_eq!(app.opts.models, Some(3));
        assert!(app.menu.options.open(page));
        app.menu.options.report("interrompu");
        app.option_input(Input::Defaults);
        assert_eq!(app.opts.models, Some(3));
        app.option_input(Input::Back);
        app.option_input(Input::Defaults);
        assert_eq!(app.opts.models, None);
        assert_eq!(app.menu.options.display.current, app.menu.options.display.defaults);
    }
}

#[test]
fn profiles_can_be_refined_and_reopened_without_installing_packs() {
    let mut state = Options { has_choices: true, ..Default::default() };
    state.display.current.limit = 58;
    state.display.current.texture_memory = 1536;
    state.display.current.effects.exposure = 125;
    state.display.current.lively = false;
    assert!(state.open(Display));
    assert!(state.choosing_preset() && !state.adjustable());
    for preset in Preset::ALL {
        state.input(Input::Select);
        assert_eq!(state.preset(), Some(preset));
        assert!(state.question().is_none() && state.take_order().is_none());
        let d = state.display.current;
        assert_eq!((d.limit, d.texture_memory, d.effects.exposure, d.lively), (58, 1536, 125, false));
    }
    state.input(Input::Adjust(1));
    assert_eq!(state.preset(), Some(Preset::Ultra));
    state.input(Input::Move(2));
    state.input(Input::Adjust(1));
    assert!(state.page == Edit(Display) && !state.choosing_preset());
    state.input(Input::Select);
    assert!(state.page == Edit(Detail) && state.adjustable());
    state.input(Input::Move(1));
    state.input(Input::Adjust(-1));
    assert_eq!(state.preset(), None);
    state.input(Input::Back);
    assert!(state.page == Edit(Display) && state.selected == 2);
    state.input(Input::Move(-2));
    state.input(Input::Adjust(-1));
    assert_eq!(state.preset(), Some(Preset::Ultra));
    state.input(Input::Select);
    assert_eq!(state.preset(), Some(Preset::Original));
    state.report("interrompu");
    assert!(!state.choosing_preset(), "la boîte de dialogue a la main");
}

#[test]
fn graphics_defaults_reset_only_the_open_page_and_back_retraces_each_link() {
    let mut state = Options { has_choices: true, ..Default::default() };
    state.high_res.installed = 3;
    for (i, &field) in Display.rows().iter().enumerate() {
        let Field::Link(section) = field else { continue };
        let d = &mut state.display.current;
        *d = state.display.defaults;
        d.lively = false;
        d.texture_memory = 768;
        if section == Section::Screen {
            d.effects.bloom = 50;
        } else {
            d.limit = 73;
        }
        let saved = *d;
        assert!(state.open(Display));
        state.input(Input::Move(i as i32));
        state.input(Input::Select);
        assert!(state.page == Edit(section) && state.selected == 0);
        for _ in section.rows() {
            let before = state.display.current;
            state.input(Input::Select);
            assert_ne!(state.display.current, before, "{section:?} ligne {}", state.selected);
            state.input(Input::Move(1));
        }
        state.input(Input::Defaults);
        assert_eq!(state.display.current, saved, "{section:?}");
        state.input(Input::Back);
        assert!(state.page == Edit(Display) && state.selected == i);
        state.input(Input::Defaults);
        let mut all = state.display.defaults;
        all.lively = false;
        all.texture_memory = 768;
        assert_eq!(state.display.current, all);
        state.input(Input::Back);
        assert!(state.page == Categories && state.selected == Display as usize);
    }
    assert!(state.open(Distance));
    state.input(Input::Back);
    assert!(state.page == Categories && state.selected == Distance as usize);
}

#[test]
fn unsupported_modes_keep_the_preference_until_an_available_choice_is_made() {
    let mut state = Options { has_choices: true, no_fsr3: true, no_rays: true, ..Default::default() };
    state.display.current.rays = 3;
    state.display.current.scale.set_upscaler(Upscaler::Fsr3);
    assert!(state.open(Section::Screen));
    state.input(Input::Move(3));
    state.input(Input::Adjust(1));
    assert_eq!(state.display.current.scale.upscaler(), Upscaler::Fsr3, "repli sur FSR 1, déjà au maximum");
    state.input(Input::Move(1));
    state.input(Input::Select);
    assert!(!state.display.current.smooth, "le repli laisse régler l'anticrénelage");
    state.input(Input::Move(-1));
    state.input(Input::Select);
    assert_eq!(state.display.current.scale.upscaler(), Upscaler::Plain);
    state.input(Input::Adjust(1));
    state.input(Input::Adjust(1));
    assert_eq!(state.display.current.scale.upscaler(), Upscaler::Fsr1);
    state.no_fsr3 = false;
    state.input(Input::Adjust(1));
    state.input(Input::Move(1));
    state.input(Input::Select);
    state.input(Input::Adjust(1));
    assert!(!state.adjustable() && !state.display.current.smooth, "FSR 3 garde le choix antérieur");
    assert!(state.open(Light));
    state.input(Input::Move(-1));
    assert!(!state.adjustable());
    state.input(Input::Select);
    state.input(Input::Adjust(-1));
    state.input(Input::Defaults);
    assert_eq!(state.display.current.rays, 3);
    assert!(state.open(Display));
    state.input(Input::Select);
    assert_eq!(state.preset(), Some(Preset::Original));
    assert_eq!(state.display.current.rays, 3);
}

#[test]
fn xml_options_use_the_drawn_targets_for_arrows_and_dragging() {
    let mut library = Library::default();
    library.add_file(
        "menus\\test.xml",
        br#"<menu name="Test">
        <rect name="settings_container"/>
        <rect name="options_container"><height>200</height></rect>
        <hotrect name="main_back_button"/>
        <hotrect name="main_defaults_button"/>
        <template name="lb_item_template"><hotrect name="category"/></template>
        <template name="lb_meter_template">
            <hotrect name="row">
                <locus>&true;</locus><target>&true;</target><width>300</width>
                <y><copy src="me()" trait="_y"/></y>
                <text name="ListItemText"><string><copy src="parent()" trait="string"/></string></text>
                <hotrect name="lb_meter_hotrect">
                    <target>&true;</target><depth>1</depth><x>50</x><width>200</width><height>25</height>
                </hotrect>
                <image name="lb_meter_right">
                    <target>&true;</target><depth>2</depth><x>260</x><width>20</width><height>25</height>
                </image>
            </hotrect>
        </template>
    </menu>"#,
    );
    let mut tiles = Tiles::new(library);
    let root = tiles.load_menu("test.xml").unwrap();
    let mut panel = Panel::build(&mut tiles, root, &EsmContents::default()).unwrap();
    let mut state = Options::default();
    assert!(!panel.has_choices());
    assert!(!state.open(Controls));
    assert!(!state.open(Display));
    assert!(!state.active());
    state.input(Input::Open);
    state.input(Input::Move(1));
    state.input(Input::Select);
    panel.update(&mut tiles, root, &state);
    let hot = tiles.draw(root, &mut DrawList::default(), &Default::default(), Default::default());
    panel.targets(&hot, &mut state);

    // Sur la deuxième ligne, la flèche et la jauge passent devant la ligne.
    assert_eq!(state.click([270.0, 42.0]), Some(Input::Adjust(1)));
    assert_eq!(state.selected, 1);
    assert_eq!(state.click([150.0, 42.0]), Some(Input::Set(1, 10)));
    assert_eq!(state.hover([-30.0, 100.0]), Some(Input::Set(1, 0)));
    assert_eq!(state.hover([310.0, 125.0]), Some(Input::Set(1, 20)));
    state.release();
    assert_eq!(state.hover([60.0, 40.0]), None);
    state.click([150.0, 42.0]);
    state.input(Input::Back);
    assert_eq!(state.hover([270.0, 42.0]), None);
    assert_eq!(state.click([270.0, 42.0]), None);
}

/// Les essais avec le jeu lisent les ressources installées sans écrire dans le profil.
fn installed() -> (Menu, EsmContents, Character) {
    use crate::formats::esm;
    use crate::game::menu::{Interface, Palette, SystemColors};
    use crate::vfs::VirtualFileSystem;

    let data = std::env::var_os("FNV_DATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(crate::vfs::default_data_path);
    let vfs = std::sync::Arc::new(VirtualFileSystem::mount(data).unwrap());
    let settings = crate::render::world::game_settings(&vfs);
    let esm = esm::load_groups(&vfs.data_path().join(crate::DEFAULT_ESM), Some(esm::INTERFACE_GROUPS)).unwrap();
    let library = Library::load(vfs.clone(), &settings, esm.texts.clone());
    let mut menu = Menu::new(Palette::from_settings(&settings));
    menu.attach(Interface::new(Tiles::new(library), SystemColors::from_settings(&settings), &esm));
    menu.load_extras(&vfs, &settings, &esm);
    assert!(menu.has_options());
    let character = Character::new(&esm);
    (menu, esm, character)
}

#[test]
#[ignore = "lit le dossier Data de l'installation"]
fn installed_loading_menu_uses_one_tip_and_four_roulette_layers() {
    use crate::render::ui::{Align, Command};
    let (mut menu, esm, character) = installed();
    menu.go_to(Screen::Loading);
    menu.preview_loading(&esm);
    let mut list = DrawList::default();
    for size in [(1024, 768), (1280, 720), (1920, 1080), (3440, 1440)] {
        let [w, h] = crate::render::ui::canvas_size(size.0, size.1);
        menu.draw(&mut list, size, &esm, &character, None, &Default::default());
        let mut tips = 0;
        let mut layers = 0;
        for command in list.commands() {
            match command {
                Command::Text { rect, text, align, .. } => {
                    assert_eq!(*align, Align::Center);
                    assert!(!text.is_empty());
                    assert!(rect.y > 0. && rect.bottom() < h * 0.6);
                    assert!((rect.x + rect.width * 0.5 - w * 0.5).abs() <= 1.);
                    tips += 1;
                }
                Command::Image { path, rect, .. } if path.contains("load_roulette_") => {
                    assert!(rect.x >= 0. && rect.right() <= w && rect.bottom() <= h);
                    if path.ends_with("wheel.dds") {
                        assert_eq!(rect.width, rect.height);
                        assert_eq!(rect.x + rect.width / 2., w / 2.);
                    }
                    layers += 1;
                }
                _ => {}
            }
        }
        assert_eq!((tips, layers), (1, 4));
    }
}

#[test]
#[ignore = "lit le dossier Data de l'installation"]
fn installed_start_and_pause_targets() {
    use crate::game::menu::{Action, Page};
    let (mut menu, esm, character) = installed();
    menu.has_saves = true;
    for size in [(1024, 768), (1280, 800), (1920, 1080), (3440, 1440)] {
        let draw = |m: &mut Menu| {
            m.draw(&mut DrawList::default(), size, &esm, &character, None, &Default::default())
        };
        let width = crate::render::ui::canvas_size(size.0, size.1)[0];
        menu.go_to(Screen::Main);
        draw(&mut menu);
        assert!(!menu.focused);
        let point = [width - 100., 480.];
        menu.hover(point);
        assert!(menu.focused);
        assert_eq!(menu.click(point, &esm), Action::Options);
        menu.hover([10., 10.]);
        assert!(!menu.focused);
        assert_eq!(menu.click([width - 100., 336.], &esm), Action::Continue);
        assert_eq!(menu.click([width - 100., 384.], &esm), Action::NewGame);
        assert_eq!(menu.click([width - 100., 432.], &esm), Action::Load);
        assert_eq!(menu.click([width - 100., 624.], &esm), Action::Quit);

        menu.go_to(Screen::Pause);
        menu.can_save = false;
        draw(&mut menu);
        assert_eq!(menu.click([width - 100., 408.], &esm), Action::None);
        menu.can_save = true;
        draw(&mut menu);
        assert_eq!(menu.click([width - 100., 408.], &esm), Action::Save);
        assert_eq!(menu.click([width - 100., 552.], &esm), Action::Page(Page::Help));
        assert_eq!(menu.click([width - 100., 600.], &esm), Action::Page(Page::Leave));
        menu.open_page(Page::Leave);
        assert_eq!(menu.click([width - 100., 600.], &esm), Action::None);
        draw(&mut menu);
        assert_eq!(menu.activate(&esm), Action::Page(Page::Root));
        assert_eq!(menu.click([width - 100., 432.], &esm), Action::MainMenu);
        assert_eq!(menu.click(point, &esm), Action::Quit);
        assert!(menu.back_page());
        assert_eq!(menu.selection(), 5);
    }
}

#[track_caller]
fn click(m: &mut Menu, hit: Hit) {
    let rect = m.options.hot.iter().find(|(_, h)| *h == hit)
        .unwrap_or_else(|| panic!("Cible {hit:?} introuvable, sélection {}", m.options.selected)).0;
    let center = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
    assert_eq!(m.options.hit(center).unwrap().1, hit);
    let input = m.options.click(center).unwrap();
    m.options.input(input);
    m.options.release();
}

#[test]
#[ignore = "lit le dossier Data de l'installation"]
fn installed_graphics_links_and_arrows_fit_start_and_pause() {
    let (mut menu, esm, character) = installed();
    for screen in [Screen::Main, Screen::Pause] {
        for size in [(1024, 768), (1280, 800), (1920, 1080), (3440, 1440)] {
            let draw = |m: &mut Menu| {
                m.draw(&mut DrawList::default(), size, &esm, &character, None, &Default::default());
                assert!(m.options_fit(), "hors cadre en {size:?}");
            };
            menu.go_to(screen);
            menu.options.no_rays = false;
            menu.options.display.current = Default::default();
            assert!(menu.options.open(Display));
            for preset in Preset::ALL {
                draw(&mut menu);
                click(&mut menu, Hit::Arrow(0, 1));
                assert_eq!(menu.options.preset(), Some(preset));
                assert!(menu.options.question().is_none());
            }
            let [width, height] = crate::render::ui::canvas_size(size.0, size.1);
            for (link, &field) in Display.rows().iter().enumerate() {
                let Field::Link(section) = field else { continue };
                draw(&mut menu);
                click(&mut menu, Hit::Row(link));
                assert!(menu.options.page == Edit(section) && menu.options.hot.is_empty());
                for i in 0..section.rows().len() {
                    draw(&mut menu);
                    let mut arrows = 0;
                    for &(rect, hit) in &menu.options.hot {
                        assert!(rect.x >= 0. && rect.y >= 0. && rect.right() <= width + 0.5 && rect.bottom() <= height + 0.5);
                        if let Hit::Arrow(row, _) = hit {
                            assert_eq!(row, i);
                            let point = [rect.x + rect.width / 2., rect.y + rect.height / 2.];
                            assert_eq!(menu.options.hit(point).unwrap().1, hit);
                            arrows += 1;
                        }
                    }
                    assert!(arrows > 0, "{section:?} ligne {i}, {size:?}");
                    menu.options.input(Input::Move(1));
                }
                click(&mut menu, Hit::Back);
                assert!(menu.options.page == Edit(Display) && menu.options.selected == link);
            }
            menu.options.no_rays = true;
            assert!(menu.options.open(Light));
            menu.options.input(Input::Move(-1));
            draw(&mut menu);
            assert!(!menu.options.hot.iter().any(|(_, h)| matches!(h, Hit::Arrow(..))));
        }
    }
}

#[test]
#[ignore = "lit le dossier Data de l'installation (FNV_DATA ou chemin par défaut)"]
fn installed_display_menu() {
    let (mut menu, esm, character) = installed();
    for screen in [Screen::Main, Screen::Pause] {
        for size in [(1024, 768), (1920, 1080), (3440, 1440)] {
            let draw = |m: &mut Menu| {
                m.draw(&mut DrawList::default(), size, &esm, &character, None, &Default::default())
            };
            menu.go_to(screen);
            menu.options.input(Input::Open);
            draw(&mut menu);
            click(&mut menu, Hit::Category(Display as usize));
            menu.options.display.current = Default::default();
            // La question s'affiche dans la boîte du jeu, et se répond à la souris.
            menu.options.high_res.installed = 0;
            draw(&mut menu);
            click(&mut menu, Hit::Row(2));
            draw(&mut menu);
            click(&mut menu, Hit::Arrow(0, 1));
            draw(&mut menu);
            assert!(menu.options.question().is_some() && menu.options.hot.is_empty());
            assert_eq!(menu.options.answer_boxes.len(), 2, "Oui, Non");
            let no = menu.options.answer_boxes[1].0;
            let input = menu.options.click([no.x + no.width / 2.0, no.y + no.height / 2.0]).unwrap();
            menu.options.input(input);
            assert!(menu.options.question().is_none() && menu.options.take_order().is_none());
            menu.options.high_res.installed = 3;
            menu.options.display.current = Default::default();
            menu.options.input(Input::Back);
            draw(&mut menu);
            click(&mut menu, Hit::Row(1));
            draw(&mut menu);
            assert!(menu.options_fit(), "la dernière ligne sort du cadre en {size:?}");
            click(&mut menu, Hit::Arrow(0, -1));
            assert!(!menu.options.display.current.vsync);
            menu.options.input(Input::Move(1));
            for (step, rate) in [(1, 30), (1, 40), (-1, 30), (-1, 0)] {
                draw(&mut menu);
                click(&mut menu, Hit::Arrow(1, step));
                assert_eq!(menu.options.display.current.limit, rate);
            }
            menu.options.input(Input::Move(1));
            for (step, expected) in [(-1, 85), (-1, 77), (1, 85)] {
                draw(&mut menu);
                click(&mut menu, Hit::Arrow(2, step));
                assert_eq!(menu.options.display.current.scale.percent(), expected);
            }
            menu.options.input(Input::Move(1));
            draw(&mut menu);
            click(&mut menu, Hit::Arrow(3, 1));
            assert_eq!(menu.options.display.current.scale.upscaler(), Upscaler::Fsr1);
            assert_eq!(menu.options.display.current.scale.percent(), 85);
            menu.options.input(Input::Move(1));
            for (target, expected) in [(Hit::Arrow(4, -1), false), (Hit::Row(4), true), (Hit::Row(4), false)] {
                draw(&mut menu);
                click(&mut menu, target);
                assert_eq!(menu.options.display.current.smooth, expected);
            }
            let bottom = |hit| menu.options.hot.iter().find(|(_, h)| *h == hit).unwrap().0;
            assert!(bottom(Hit::Row(4)).bottom() <= crate::render::ui::CANVAS_HEIGHT, "la dernière ligne sort de l'écran");
            click(&mut menu, Hit::Back);
            draw(&mut menu);
            click(&mut menu, Hit::Row(2));
            for (step, expected) in [(1, 2048), (1, 4096), (-1, 2048)] {
                draw(&mut menu);
                let targets = &menu.options.hot;
                let row = targets.iter().filter(|(_, h)| *h == Hit::Row(0)).map(|(r, _)| r.right());
                let right = row.reduce(f32::max).unwrap();
                for (rect, _) in targets.iter().filter(|(_, h)| *h == Hit::Arrow(0, 1)) {
                    assert!(rect.right() <= right + 0.5, "{} > {right}", rect.right());
                }
                click(&mut menu, Hit::Arrow(0, step));
                assert_eq!(menu.options.display.current.texture_side(), expected);
            }
            draw(&mut menu);
            click(&mut menu, Hit::Row(0));
            assert_eq!(menu.options.display.current.texture_side(), 4096);
            draw(&mut menu);
            click(&mut menu, Hit::Row(0));
            assert_eq!(menu.options.display.current.texture_side(), 512);
            menu.options.input(Input::Move(1));
            for (target, expected) in [(Hit::Arrow(1, 1), 1), (Hit::Arrow(1, 1), 2), (Hit::Arrow(1, 1), 3), (Hit::Row(1), 0)] {
                draw(&mut menu);
                click(&mut menu, target);
                assert_eq!(menu.options.display.current.models, expected);
            }
            draw(&mut menu);
            click(&mut menu, Hit::Arrow(1, 1));
            click(&mut menu, Hit::Back);
            draw(&mut menu);
            click(&mut menu, Hit::Row(5));
            assert!(!menu.options.display.current.interiors);
            menu.options.input(Input::Move(4));
            for (target, expected) in [(Hit::Arrow(4, 1), true), (Hit::Row(4), false), (Hit::Row(4), true)] {
                draw(&mut menu);
                click(&mut menu, target);
                assert_eq!(menu.options.display.current.interiors, expected);
            }
            click(&mut menu, Hit::Back);
            assert!(menu.options.page == Edit(Display) && menu.options.selected == 5);
            draw(&mut menu);
            click(&mut menu, Hit::Defaults);
            assert!(!menu.options.display.current.interiors);
            assert!(menu.options.display.current.smooth);
            assert_eq!(menu.options.display.current.models, crate::game::display::Display::default().models);
            assert_eq!(menu.options.display.current.texture_side(), 1024);
            assert!(menu.options.display.current.vsync);
            assert_eq!(menu.options.display.current.scale.upscaler(), Upscaler::Plain);
            assert_eq!(menu.options.display.current.scale.percent(), 100);
            click(&mut menu, Hit::Back);
            assert!(menu.options.page == Categories);
        }
    }
}

#[test]
#[ignore = "lit le dossier Data de l'installation (FNV_DATA ou chemin par défaut)"]
fn installed_controls_menu() {
    let (mut menu, esm, character) = installed();
    assert!(menu.options.has_choices);
    for screen in [Screen::Main, Screen::Pause] {
        for size in [(1024, 768), (1920, 1080), (3440, 1440)] {
            let draw = |m: &mut Menu| {
                m.draw(&mut DrawList::default(), size, &esm, &character, None, &Default::default())
            };
            menu.go_to(screen);
            menu.options.input(Input::Open);
            draw(&mut menu);
            click(&mut menu, Hit::Category(1));
            draw(&mut menu);
            click(&mut menu, Hit::Gauge(0));
            assert_eq!(menu.options.ticks(0), 10);
            menu.options.input(Input::Move(1));
            for expected in [true, false] {
                draw(&mut menu);
                click(&mut menu, Hit::Arrow(1, if expected { 1 } else { -1 }));
                assert_eq!(menu.options.controls.current.invert_y, expected);
            }
            assert!(menu.options_fit(), "commandes hors cadre en {size:?}");
            for i in 2..=4 {
                menu.options.input(Input::Move(1));
                draw(&mut menu);
                click(&mut menu, Hit::Gauge(i));
                assert_eq!(menu.options.ticks(i), TICKS / 2);
            }
            menu.options.input(Input::Move(1));
            for expected in [true, false] {
                draw(&mut menu);
                click(&mut menu, Hit::Arrow(5, if expected { 1 } else { -1 }));
                assert_eq!(menu.options.controls.current.pad.adaptive, expected);
            }
            menu.options.input(Input::Move(1));
            menu.options.pad_name = Some("DualSense");
            draw(&mut menu);
            assert!(menu.options_fit());
            assert!(menu.options.testing_pad());
            click(&mut menu, Hit::Row(6));
            assert!(!menu.options.hot.iter().any(|(_, h)| matches!(h, Hit::Arrow(6, _))));
            menu.options.input(Input::Move(1));
            for layout in controls::Layout::ALL {
                draw(&mut menu);
                assert!(menu.options_fit(), "{layout:?} {size:?}");
                assert_eq!(menu.options.controls.current.pad.layout, layout);
                click(&mut menu, Hit::Row(7));
            }
            assert_eq!(menu.options.controls.current.pad.layout, controls::Layout::Vegas);
            menu.options.input(Input::Move(1));
            for value in [true, false] {
                draw(&mut menu);
                assert!(menu.options_fit());
                click(&mut menu, Hit::Arrow(8, if value { 1 } else { -1 }));
                assert_eq!(menu.options.controls.current.pad.toggle_aim, value);
            }
            click(&mut menu, Hit::Back);
            draw(&mut menu);
            click(&mut menu, Hit::Category(0));
            draw(&mut menu);
            assert_eq!(
                menu.options.hot.iter().filter(|(_, h)| matches!(h, Hit::Gauge(_))).count(),
                Volume::ALL.len()
            );
        }
    }
}

#[test]
#[ignore = "lit le dossier Data de l'installation (FNV_DATA ou chemin par défaut)"]
fn installed_audio_menu() {
    let (mut menu, esm, character) = installed();
    for screen in [Screen::Main, Screen::Pause] {
        menu.go_to(screen);
        menu.options.input(Input::Open);
        menu.options.input(Input::Select);
        for size in [(1024, 768), (1920, 1080), (3440, 1440)] {
            menu.draw(&mut DrawList::default(), size, &esm, &character, None, &Default::default());
            let target = |wanted| menu.options.hot.iter().find(|(_, h)| *h == wanted).unwrap().0;
            assert!(target(Hit::Defaults).bottom() <= target(Hit::Back).y + 1.0);
            for i in 0..Volume::ALL.len() {
                let bar = target(Hit::Gauge(i));
                assert!(bar.width > 0.0 && bar.height > 0.0);
                let center = [bar.x + bar.width / 2.0, bar.y + bar.height / 2.0];
                assert!(matches!(menu.options.hit(center), Some((_, Hit::Gauge(k))) if k == i));
            }
        }
    }
}

/// À la page « Détails », sur la ligne des textures, sans rien d'installé.
fn choosing_textures() -> Options {
    let mut state = Options { has_choices: true, answers: ["Oui".into(), "Non".into()], ..Default::default() };
    assert!(state.open(Detail));
    let row = Detail.rows().iter().position(|field| matches!(field, Field::Textures)).unwrap();
    state.input(Input::Move(row as i32));
    state
}

#[test]
fn holding_no_does_not_confirm_a_texture_transfer() {
    use crate::KeyCode::{ArrowDown, Enter};
    for stop in [false, true] {
        let mut app = crate::App::new(crate::Options::default());
        app.menu.options = choosing_textures();
        if stop {
            app.menu.options.display.current.set_textures(2);
            app.menu.options.high_res.progress = Some(34);
        }
        app.option_input(Input::Adjust(if stop { -1 } else { 1 }));
        assert!(app.local_press(ArrowDown, false, false));
        app.option_key(ArrowDown, false);
        assert_eq!(app.menu.options.question().unwrap().selected, 1);
        if app.local_press(ArrowDown, true, false) {
            app.option_key(ArrowDown, true);
        }
        app.option_key(Enter, false);
        assert!(app.menu.options.question().is_none());
        assert_eq!(app.menu.options.take_order(), None);
        assert!(!app.local_press(ArrowDown, true, false));
        app.local_keys.remove(&ArrowDown);
        assert!(app.local_press(ArrowDown, false, false));
        assert!(app.local_press(ArrowDown, true, false));
    }
}

#[test]
fn going_past_the_games_own_textures_offers_to_install_them() {
    let mut state = choosing_textures();
    state.input(Input::Adjust(-1));
    state.input(Input::Adjust(1));
    assert!(state.question().is_none(), "512 et 1K viennent du jeu");
    state.input(Input::Adjust(1));
    let view = state.question().unwrap();
    assert!(view.text.contains("haute résolution ?") && view.text.contains("9,4 Go"), "{}", view.text);
    // La question retient toutes les commandes, et la souris n'atteint plus la liste.
    state.input(Input::Adjust(1));
    assert_eq!(state.display.current.texture_level(), 2);
    assert_eq!(state.question().unwrap().selected, 1);
    state.input(Input::Move(1));
    state.input(Input::Select);
    assert!(state.question().is_none());
    assert_eq!((state.take_order(), state.take_order()), (Some(Order::Install(2)), None));
}

#[test]
fn a_refusal_holds_until_the_page_closes() {
    let mut state = choosing_textures();
    state.input(Input::Adjust(1));
    state.input(Input::Back);
    assert!(state.editing(), "Échap répond non sans quitter la page");
    state.input(Input::Adjust(1));
    assert!(state.question().is_none());
    assert_eq!((state.display.current.texture_level(), state.take_order()), (3, None));
    state.input(Input::Back);
    assert!(state.open(Detail));
    state.display.current.set_textures(1);
    state.input(Input::Adjust(1));
    assert!(state.question().is_some());
}

#[test]
fn an_installed_pack_asks_nothing_and_a_running_one_can_be_stopped() {
    let mut state = choosing_textures();
    state.high_res.installed = 2;
    state.input(Input::Adjust(1));
    assert!(state.question().is_none());
    state.input(Input::Adjust(1));
    assert!(state.question().unwrap().text.contains("17,2 Go"), "le 4K est un autre pack");
    state.input(Input::Back);
    state.high_res = HighRes { installed: 0, progress: Some(34) };
    state.input(Input::Adjust(-1));
    assert!(state.question().is_none());
    state.input(Input::Adjust(-1));
    assert!(state.question().unwrap().text.starts_with("Arrêter"));
    state.input(Input::Select);
    assert_eq!(state.take_order(), Some(Order::Stop));
    // Un échec se lit, puis se ferme.
    state.report("pas de connexion");
    state.input(Input::Move(1));
    assert_eq!(state.question().unwrap().selected, 0);
    state.input(Input::Select);
    assert!(state.question().is_none() && state.editing());
}

#[test]
#[ignore = "lit le dossier Data de l'installation"]
fn installed_dismemberment_arrows_work_in_start_and_pause_menus() {
    use crate::game::display::Dismemberment::*;
    let (mut menu, esm, character) = installed();
    for screen in [Screen::Main, Screen::Pause] {
        for size in [(1024, 768), (1920, 1080), (3440, 1440)] {
            let draw = |m: &mut Menu| {
                m.draw(&mut DrawList::default(), size, &esm, &character, None, &Default::default())
            };
            menu.go_to(screen);
            menu.options.input(Input::Open);
            draw(&mut menu);
            click(&mut menu, Hit::Category(Gameplay as usize));
            menu.options.display.current = Default::default();
            let row = Gameplay.rows().len() - 1;
            for _ in 0..row {
                menu.options.input(Input::Move(1));
            }
            for (arrow, expected) in [(1, AllWeapons), (-1, ByWeapon), (-1, Off)] {
                draw(&mut menu);
                assert!(menu.options_fit(), "jouabilité hors cadre en {size:?}");
                click(&mut menu, Hit::Arrow(row, arrow));
                assert_eq!(menu.options.display.current.dismemberment, expected);
            }
            menu.options.input(Input::Back);
            menu.options.input(Input::Back);
        }
    }
}
