const DEMO_MARKER: u8 = 0x80;

#[derive(Clone)]
pub struct DemoPlayer {
    data: Vec<u8>,
    pos: usize,
    pub skill: Skill,
    pub episode: u8,
    pub map_num: u8,
}

impl DemoPlayer {
    pub fn load(wad: &Wad, lump_name: &str) -> Option<Self> {
        let data = wad.lump_data(lump_name).ok()?.to_vec();
        if data.len() < 13 {
            return None;
        }
        let version = data[0];
        if version != 109 && version != 110 {
            return None;
        }
        let skill = match data[1] {
            0 => Skill::Baby,
            1 => Skill::Easy,
            2 => Skill::Medium,
            3 => Skill::Hard,
            _ => Skill::Nightmare,
        };
        let episode = data[2].max(1);
        let map_num = data[3].max(1);
        Some(Self {
            data,
            pos: 13,
            skill,
            episode,
            map_num,
        })
    }

    pub fn next_tic(&mut self) -> Option<TicCmd> {
        let &first = self.data.get(self.pos)?;
        if first == DEMO_MARKER || self.pos + 4 > self.data.len() {
            return None;
        }
        let cmd = TicCmd {
            forward_move: self.data[self.pos] as i8,
            side_move: self.data[self.pos + 1] as i8,
            angle_turn: ((self.data[self.pos + 2] as i8) as i16) << 8,
            buttons: self.data[self.pos + 3],
        };
        self.pos += 4;
        Some(cmd)
    }
}

struct UiPatches {
    titlepic: Option<Patch>,
    credit: Option<Patch>,
    help1: Option<Patch>,
    help2: Option<Patch>,
    stbar: Option<Patch>,
    sttpercent: Option<Patch>,
    sttnum: [Option<Patch>; 10],
    stysnum: [Option<Patch>; 10],
    stgnum: [Option<Patch>; 10],
    stkeys: [Option<Patch>; 6],
    faces: Vec<Patch>,
    face_dead: Option<Patch>,
    font: [Option<Patch>; 64],
    m_doom: Option<Patch>,
    m_ngame: Option<Patch>,
    m_quitg: Option<Patch>,
    m_episod: Option<Patch>,
    m_epi: [Option<Patch>; 4],
    m_skill: Option<Patch>,
    m_newg: Option<Patch>,
    m_skills: [Option<Patch>; 5],
    m_skull: [Option<Patch>; 2],
    wimap0: Option<Patch>,
}

fn load_patch(wad: &Wad, name: &str) -> Option<Patch> {
    wad.lump_data(name).ok().and_then(|d| Patch::parse(&d).ok())
}

impl UiPatches {
    fn load(wad: &Wad) -> Self {
        let sttnum = core::array::from_fn(|i| load_patch(wad, &format!("STTNUM{i}")));
        let stysnum = core::array::from_fn(|i| load_patch(wad, &format!("STYSNUM{i}")));
        let stgnum = core::array::from_fn(|i| load_patch(wad, &format!("STGNUM{i}")));
        let stkeys = core::array::from_fn(|i| load_patch(wad, &format!("STKEYS{i}")));
        let font = core::array::from_fn(|i| load_patch(wad, &format!("STCFN{:03}", 33 + i)));

        let mut faces = Vec::new();
        for pain in 0..5 {
            for turn in 0..3 {
                if let Some(p) = load_patch(wad, &format!("STFST{pain}{turn}")) {
                    faces.push(p);
                }
            }
        }

        let m_epi = [
            load_patch(wad, "M_EPI1"),
            load_patch(wad, "M_EPI2"),
            load_patch(wad, "M_EPI3"),
            load_patch(wad, "M_EPI4"),
        ];
        let m_skills = [
            load_patch(wad, "M_JKILL"),
            load_patch(wad, "M_ROUGH"),
            load_patch(wad, "M_HURT"),
            load_patch(wad, "M_ULTRA"),
            load_patch(wad, "M_NMARE"),
        ];

        Self {
            titlepic: load_patch(wad, "TITLEPIC"),
            credit: load_patch(wad, "CREDIT"),
            help1: load_patch(wad, "HELP1"),
            help2: load_patch(wad, "HELP2"),
            stbar: load_patch(wad, "STBAR"),
            sttpercent: load_patch(wad, "STTPRCNT"),
            sttnum,
            stysnum,
            stgnum,
            stkeys,
            faces,
            face_dead: load_patch(wad, "STFDEAD0"),
            font,
            m_doom: load_patch(wad, "M_DOOM"),
            m_ngame: load_patch(wad, "M_NGAME"),
            m_quitg: load_patch(wad, "M_QUITG"),
            m_episod: load_patch(wad, "M_EPISOD"),
            m_epi,
            m_skill: load_patch(wad, "M_SKILL"),
            m_newg: load_patch(wad, "M_NEWG"),
            m_skills,
            m_skull: [load_patch(wad, "M_SKULL1"), load_patch(wad, "M_SKULL2")],
            wimap0: load_patch(wad, "WIMAP0"),
        }
    }
}

struct EngineAssets {
    palettes: PaletteSet,
    colormaps: Colormap,
    textures: TextureSet,
    flats: FlatSet,
    sprites: SpriteSet,
    ui: UiPatches,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PageKind {
    Title,
    Credit,
    Help,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum MenuState {
    Closed,
    Main { sel: usize },
    Episode { sel: usize },
    Skill { episode: u8, sel: usize },
    QuitConfirm,
}

pub enum GameMode {
    DemoPage {
        page: PageKind,
        tics_left: i32,
    },
    DemoPlay {
        demo: DemoPlayer,
        level: Box<Level>,
        player: Player,
    },
    Playing {
        level: Box<Level>,
        player: Player,
        automap: bool,
    },
    Intermission {
        next_ep: u8,
        next_map: u8,
        kills_pct: i32,
        items_pct: i32,
        secrets_pct: i32,
        tics: i32,
        carry_player: Player,
    },
}

pub struct Engine {
    pub wad: Wad,
    assets: Box<EngineAssets>,
    renderer: Box<Renderer>,
    fb: Framebuffer,
    pub rng: Rng,
    pub mode: GameMode,
    menu: MenuState,
    wipe: Option<ScreenWipe>,
    demo_seq: u8,
    pub skill: Skill,
    quit_requested: bool,
    needs_render: bool,
    pub tic_count: u32,
}

impl Engine {
    pub fn new(wad: Wad) -> Result<Self, WadError> {
        let assets = Box::new(EngineAssets {
            palettes: PaletteSet::load(&wad)?,
            colormaps: Colormap::load(&wad)?,
            textures: TextureSet::load(&wad)?,
            flats: FlatSet::load(&wad)?,
            sprites: SpriteSet::load(&wad)?,
            ui: UiPatches::load(&wad),
        });

        let mut engine = Self {
            wad,
            assets,
            renderer: Box::new(Renderer::new(168)),
            fb: Framebuffer::new(),
            rng: Rng::new(),
            mode: GameMode::DemoPage {
                page: PageKind::Title,
                tics_left: 170,
            },
            menu: MenuState::Closed,
            wipe: None,
            demo_seq: 0,
            skill: Skill::Medium,
            quit_requested: false,
            needs_render: false,
            tic_count: 0,
        };
        engine.render_current();
        Ok(engine)
    }

    pub fn is_quit_requested(&self) -> bool {
        self.quit_requested
    }

    pub fn is_in_gameplay(&self) -> bool {
        matches!(self.mode, GameMode::Playing { .. })
            && matches!(self.menu, MenuState::Closed)
            && self.wipe.is_none()
    }

    pub fn is_wiping(&self) -> bool {
        self.wipe.is_some()
    }

    pub fn framebuffer(&self) -> &Framebuffer {
        &self.fb
    }

    pub fn active_palette_index(&self) -> usize {
        if let GameMode::Playing { player, .. } | GameMode::DemoPlay { player, .. } = &self.mode {
            player.active_palette()
        } else {
            0
        }
    }

    pub fn active_palette(&self) -> &[u32; 256] {
        &self.assets.palettes.palettes[self.active_palette_index().min(13)]
    }

    pub fn start_new_game(
        &mut self,
        skill: Skill,
        episode: u8,
        map_num: u8,
    ) -> Result<(), WadError> {
        self.skill = skill;
        self.rng.clear();
        let level = Level::load(
            &self.wad,
            &self.assets.textures,
            &self.assets.flats,
            episode,
            map_num,
            skill,
            &mut self.rng,
        )?;
        let mut player = Player::new();
        player.sync_spawn_view(&level);

        self.start_wipe_transition(GameMode::Playing {
            level: Box::new(level),
            player,
            automap: false,
        });
        self.menu = MenuState::Closed;
        Ok(())
    }

    fn start_wipe_transition(&mut self, next_mode: GameMode) {
        let start = self.fb.pixels.clone();
        self.mode = next_mode;
        self.render_current();
        let end = self.fb.pixels.clone();
        self.fb.pixels = start.clone();
        self.wipe = Some(ScreenWipe::new(&start, &end, &mut self.rng));
    }

    pub fn tick(&mut self, input: &InputState, sound: &mut dyn SoundBackend) {
        self.tic_count = self.tic_count.wrapping_add(1);

        if let Some(wipe) = self.wipe.as_mut() {
            if wipe.tick(&mut self.fb) {
                self.wipe = None;
                self.needs_render = true;
            }
            return;
        }

        if self.handle_menu_input(input, sound) {
            self.needs_render = true;
            return;
        }

        let mut advance_demo = false;
        let mut exit_info: Option<(bool, u8, u8)> = None;
        let mut restart_level: Option<(u8, u8)> = None;

        match &mut self.mode {
            GameMode::DemoPage { tics_left, .. } => {
                if input.any_key_pressed {
                    self.menu = MenuState::Main { sel: 0 };
                    sound.play_sfx(SfxId::MenuOpen, 127, 128);
                } else {
                    *tics_left -= 1;
                    if *tics_left <= 0 {
                        advance_demo = true;
                    }
                }
            }
            GameMode::DemoPlay {
                demo,
                level,
                player,
            } => {
                if input.any_key_pressed {
                    self.menu = MenuState::Main { sel: 0 };
                    sound.play_sfx(SfxId::MenuOpen, 127, 128);
                } else if let Some(cmd) = demo.next_tic() {
                    let eff =
                        enemy::tick_level(level, player, cmd, demo.skill, &mut self.rng, sound);
                    if matches!(eff, SpecialEffect::ExitNormal | SpecialEffect::ExitSecret) {
                        advance_demo = true;
                    }
                } else {
                    advance_demo = true;
                }
            }
            GameMode::Playing {
                level,
                player,
                automap,
            } => {
                if input.tab_pressed {
                    *automap = !*automap;
                }
                if input.weapon_cycle != 0 {
                    super::player::cycle_weapon(player, input.weapon_cycle);
                }
                let cmd = TicCmd::from_input(input);
                let eff = enemy::tick_level(level, player, cmd, self.skill, &mut self.rng, sound);
                match eff {
                    SpecialEffect::ExitNormal => {
                        exit_info = Some((false, level.episode, level.map_num));
                    }
                    SpecialEffect::ExitSecret => {
                        exit_info = Some((true, level.episode, level.map_num));
                    }
                    _ => {}
                }
                if player.reborn_pending {
                    restart_level = Some((level.episode, level.map_num));
                }
            }
            GameMode::Intermission { tics, .. } => {
                *tics += 1;
                if *tics > 35 && (input.space_pressed || input.enter_pressed || *tics > 350) {
                    self.finish_intermission();
                    return;
                }
            }
        }

        if advance_demo {
            self.advance_demo();
            return;
        }
        if let Some((secret, ep, map_num)) = exit_info {
            self.begin_intermission(secret, ep, map_num);
            return;
        }
        if let Some((ep, map_num)) = restart_level {
            let _ = self.start_new_game(self.skill, ep, map_num);
            return;
        }

        self.needs_render = true;
    }

    /// Redraws the framebuffer for the current state. Call once per displayed
    /// frame (rendering inside `tick` would redraw up to 4x per frame when the
    /// game catches up).
    pub fn render_frame(&mut self) {
        if self.needs_render && self.wipe.is_none() {
            self.render_current();
            self.needs_render = false;
        }
    }

    fn advance_demo(&mut self) {
        self.demo_seq = (self.demo_seq + 1) % 6;
        match self.demo_seq {
            0 => self.start_wipe_transition(GameMode::DemoPage {
                page: PageKind::Title,
                tics_left: 170,
            }),
            1 => self.try_start_demo("DEMO1"),
            2 => self.start_wipe_transition(GameMode::DemoPage {
                page: PageKind::Credit,
                tics_left: 200,
            }),
            3 => self.try_start_demo("DEMO2"),
            4 => self.start_wipe_transition(GameMode::DemoPage {
                page: PageKind::Help,
                tics_left: 200,
            }),
            _ => self.try_start_demo("DEMO3"),
        }
    }

    fn try_start_demo(&mut self, lump_name: &str) {
        let Some(demo) = DemoPlayer::load(&self.wad, lump_name) else {
            self.start_wipe_transition(GameMode::DemoPage {
                page: PageKind::Title,
                tics_left: 170,
            });
            return;
        };
        self.rng.clear();
        let Ok(level) = Level::load(
            &self.wad,
            &self.assets.textures,
            &self.assets.flats,
            demo.episode,
            demo.map_num,
            demo.skill,
            &mut self.rng,
        ) else {
            self.start_wipe_transition(GameMode::DemoPage {
                page: PageKind::Title,
                tics_left: 170,
            });
            return;
        };
        let mut player = Player::new();
        player.sync_spawn_view(&level);
        self.start_wipe_transition(GameMode::DemoPlay {
            demo,
            level: Box::new(level),
            player,
        });
    }

    fn begin_intermission(&mut self, secret: bool, ep: u8, map_num: u8) {
        let (kills_pct, items_pct, secrets_pct, mut carry) = match &self.mode {
            GameMode::Playing { level, player, .. } => {
                let pct = |got: i32, tot: i32| if tot > 0 { (got * 100) / tot } else { 100 };
                (
                    pct(player.kill_count, level.total_kills),
                    pct(player.item_count, level.total_items),
                    pct(player.secret_count, level.total_secrets),
                    player.clone(),
                )
            }
            _ => return,
        };
        carry.reset_for_next_level();
        let next_map = if secret && map_num == 3 {
            9
        } else if map_num == 9 {
            4
        } else {
            (map_num + 1).min(8)
        };
        self.start_wipe_transition(GameMode::Intermission {
            next_ep: ep,
            next_map,
            kills_pct,
            items_pct,
            secrets_pct,
            tics: 0,
            carry_player: carry,
        });
    }

    fn finish_intermission(&mut self) {
        let (ep, map_num, mut carry) = match &self.mode {
            GameMode::Intermission {
                next_ep,
                next_map,
                carry_player,
                ..
            } => (*next_ep, *next_map, carry_player.clone()),
            _ => return,
        };
        self.rng.clear();
        if let Ok(level) = Level::load(
            &self.wad,
            &self.assets.textures,
            &self.assets.flats,
            ep,
            map_num,
            self.skill,
            &mut self.rng,
        ) {
            carry.sync_spawn_view(&level);
            self.start_wipe_transition(GameMode::Playing {
                level: Box::new(level),
                player: carry,
                automap: false,
            });
        }
    }

    fn handle_menu_input(&mut self, input: &InputState, sound: &mut dyn SoundBackend) -> bool {
        if input.escape_pressed {
            self.menu = match self.menu {
                MenuState::Closed => {
                    sound.play_sfx(SfxId::MenuOpen, 127, 128);
                    MenuState::Main { sel: 0 }
                }
                MenuState::Main { .. } => {
                    sound.play_sfx(SfxId::MenuClose, 127, 128);
                    MenuState::Closed
                }
                MenuState::Episode { .. } => MenuState::Main { sel: 0 },
                MenuState::Skill { .. } => MenuState::Episode { sel: 0 },
                MenuState::QuitConfirm => MenuState::Closed,
            };
            return true;
        }

        if self.menu == MenuState::Closed {
            return false;
        }

        let max_ep = if self.assets.ui.m_epi[3].is_some() {
            4
        } else {
            3
        };
        match self.menu {
            MenuState::Main { sel } => {
                if input.up_pressed || input.down_pressed {
                    sound.play_sfx(SfxId::MenuMove, 127, 128);
                    self.menu = MenuState::Main { sel: 1 - sel };
                } else if input.enter_pressed || input.space_pressed {
                    sound.play_sfx(SfxId::MenuSelect, 127, 128);
                    if sel == 0 {
                        self.menu = MenuState::Episode { sel: 0 };
                    } else {
                        self.menu = MenuState::QuitConfirm;
                    }
                }
            }
            MenuState::Episode { sel } => {
                if input.up_pressed {
                    sound.play_sfx(SfxId::MenuMove, 127, 128);
                    self.menu = MenuState::Episode {
                        sel: (sel + max_ep - 1) % max_ep,
                    };
                } else if input.down_pressed {
                    sound.play_sfx(SfxId::MenuMove, 127, 128);
                    self.menu = MenuState::Episode {
                        sel: (sel + 1) % max_ep,
                    };
                } else if input.enter_pressed || input.space_pressed {
                    sound.play_sfx(SfxId::MenuSelect, 127, 128);
                    self.menu = MenuState::Skill {
                        episode: (sel + 1) as u8,
                        sel: 2,
                    };
                }
            }
            MenuState::Skill { episode, sel } => {
                if input.up_pressed {
                    sound.play_sfx(SfxId::MenuMove, 127, 128);
                    self.menu = MenuState::Skill {
                        episode,
                        sel: (sel + 4) % 5,
                    };
                } else if input.down_pressed {
                    sound.play_sfx(SfxId::MenuMove, 127, 128);
                    self.menu = MenuState::Skill {
                        episode,
                        sel: (sel + 1) % 5,
                    };
                } else if input.enter_pressed || input.space_pressed {
                    sound.play_sfx(SfxId::MenuSelect, 127, 128);
                    let skill = match sel {
                        0 => Skill::Baby,
                        1 => Skill::Easy,
                        2 => Skill::Medium,
                        3 => Skill::Hard,
                        _ => Skill::Nightmare,
                    };
                    let _ = self.start_new_game(skill, episode, 1);
                }
            }
            MenuState::QuitConfirm => {
                if input.y_pressed || input.enter_pressed {
                    self.quit_requested = true;
                } else if input.n_pressed {
                    self.menu = MenuState::Closed;
                }
            }
            MenuState::Closed => {}
        }
        true
    }

    fn render_current(&mut self) {
        let assets = &self.assets;
        let fb = &mut self.fb;
        let renderer = &mut self.renderer;

        match &self.mode {
            GameMode::DemoPage { page, .. } => {
                fb.clear(0);
                let patch = match page {
                    PageKind::Title => assets.ui.titlepic.as_ref(),
                    PageKind::Credit => assets.ui.credit.as_ref().or(assets.ui.titlepic.as_ref()),
                    PageKind::Help => assets
                        .ui
                        .help2
                        .as_ref()
                        .or(assets.ui.help1.as_ref())
                        .or(assets.ui.credit.as_ref()),
                };
                if let Some(p) = patch {
                    fb.draw_patch(0, 0, p);
                }
            }
            GameMode::DemoPlay { level, player, .. } => {
                render_level_and_hud(renderer, fb, assets, level, player, false, self.tic_count);
            }
            GameMode::Playing {
                level,
                player,
                automap,
            } => {
                render_level_and_hud(
                    renderer,
                    fb,
                    assets,
                    level,
                    player,
                    *automap,
                    self.tic_count,
                );
            }
            GameMode::Intermission {
                kills_pct,
                items_pct,
                secrets_pct,
                ..
            } => {
                fb.clear(0);
                if let Some(bg) = &assets.ui.wimap0 {
                    fb.draw_patch(0, 0, bg);
                }
                draw_text(fb, &assets.ui, 88, 28, "FINISHED");
                draw_text(fb, &assets.ui, 72, 68, &format!("KILLS   {kills_pct}%"));
                draw_text(fb, &assets.ui, 72, 92, &format!("ITEMS   {items_pct}%"));
                draw_text(fb, &assets.ui, 72, 116, &format!("SECRETS {secrets_pct}%"));
                draw_text(fb, &assets.ui, 44, 168, "PRESS SPACE FOR NEXT LEVEL");
            }
        }
        draw_menu(fb, &assets.ui, self.menu, self.tic_count);
    }
}
