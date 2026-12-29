//! Client side: builds the tooltip for the crosshair's target and draws it.
use crate::payloads::{BLOCK_INFO, ENTITY_INFO};
use crate::settings::{self as s, Position, Role};
use crate::text::*;
use crate::{lock, MINING, TICKS};
use mod_api::{
    BlockState, ClientHost, CrosshairTarget, Direction, DrawContext, EntityRef, GuiDraw, Hand,
    HostBlockStates, Identifier, ItemKey, Text,
};
#[allow(unused_imports)]
use mod_api::prelude::*;
use mod_api::client::hud_layout::{Blend, PoseOp};
use std::sync::{Mutex, atomic::Ordering};

/// The mining bar shows while the last mining prediction is at most this many ticks old.
const MINING_FRESH: u32 = 4;
/// Container contents shown at most: two rows of nine.
const MAX_ITEMS: usize = 18;
const ITEMS_PER_ROW: usize = 9;
const HEARTS_PER_ROW: usize = 10;
const HEART_SIZE: f32 = 9.0;
const HEART_STEP: f32 = 8.0;
const LINE: f32 = 10.0;
const RESIZE_MS: f32 = 75.0;

static PANEL: Mutex<Option<PanelSize>> = Mutex::new(None);

struct PanelSize {
    from: [f32; 2],
    target: [f32; 2],
    started: u64,
}

impl PanelSize {
    fn at(&self, now: u64) -> [f32; 2] {
        let t = (now.saturating_sub(self.started) as f32 / RESIZE_MS).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        std::array::from_fn(|i| self.from[i] + (self.target[i] - self.from[i]) * eased)
    }
}

pub fn hide_panel() {
    *lock(&PANEL) = None;
}

fn panel_size(target: [f32; 2], now: u64) -> [f32; 2] {
    let mut panel = lock(&PANEL);
    let panel = panel.get_or_insert(PanelSize { from: target, target, started: now });
    let current = panel.at(now);
    if panel.target != target {
        *panel = PanelSize { from: current, target, started: now };
    }
    current
}

/// Vanilla crops whose `age` property is growth. Any modded block with an `age` property also
/// counts; vanilla's other `age` blocks (fire, cactus, sugar cane, kelp, bamboo…) use it as an
/// internal counter.
const VANILLA_CROPS: &[&str] = &[
    "wheat",
    "carrots",
    "potatoes",
    "beetroots",
    "melon_stem",
    "pumpkin_stem",
    "cocoa",
    "nether_wart",
    "sweet_berry_bush",
    "torchflower_crop",
    "pitcher_crop",
];

/// What the overlay shows: an optional icon, lines of text, a row of items (container
/// contents, an item frame's item) and optional bars (stored energy, mining).
pub struct Tooltip {
    icon: Option<ItemKey>,
    lines: Vec<(String, Role)>,
    items: Vec<(ItemKey, i32)>,
    hearts: Option<HeartRow>,
    /// How full the energy storage is, from 0 to 1.
    energy: Option<f32>,
    /// Mining progress, from 0 to 1.
    bar: Option<f32>,
}

/// The tooltip for what the crosshair is on, or None when it's on nothing.
pub fn look(host: &dyn ClientHost) -> Option<Tooltip> {
    match host.crosshair_target()? {
        CrosshairTarget::Block { pos, state, hit, .. } => {
            Some(look_block(host, [pos.x, pos.y, pos.z], state, face_of(hit.face)))
        }
        CrosshairTarget::Entity { entity, .. } => look_entity(host, entity),
        _ => None,
    }
}

fn item_key(host: &dyn ClientHost, id: &str) -> Option<ItemKey> {
    host.item_key(&Identifier::parse(id).ok()?)
}

/// The direction a hit's face normal points in (`[0, 1, 0]`: up).
pub fn face_of(normal: [i32; 3]) -> Option<Direction> {
    Direction::ALL.into_iter().find(|d| d.normal() == normal)
}

/// Whether the server is worth asking about this block. For a mod's block, `has_block_entity`
/// answers for the vanilla block it is modelled on (`template`: AE2's energy cell is an iron
/// block, so `false`), hence every modded block is asked about and the server looks for itself.
pub fn may_have_entity(host: &dyn ClientHost, state: BlockState) -> bool {
    host.block_states().has_block_entity(state) == Some(true)
        || !state.block().id(host).starts_with("minecraft:")
}

/// A face's lang key.
fn face_key(face: Direction) -> &'static str {
    match face {
        Direction::Down => "jade_horizon.face.down",
        Direction::Up => "jade_horizon.face.up",
        Direction::North => "jade_horizon.face.north",
        Direction::South => "jade_horizon.face.south",
        Direction::West => "jade_horizon.face.west",
        Direction::East => "jade_horizon.face.east",
    }
}

fn look_block(
    host: &dyn ClientHost,
    pos: [i32; 3],
    state: BlockState,
    face: Option<Direction>,
) -> Tooltip {
    let block = state.block();
    let id = block.id(host);
    let (namespace, path) = id.split_once(':').unwrap_or(("minecraft", &id));
    let mut lines = vec![(id_name(host, "block", &id), Role::Title)];
    let mut items = Vec::new();
    let mut energy = None;
    let mut face_connects = false;
    let mut has_entity = host.block_states().has_block_entity(state) == Some(true);
    let states = host.block_states();
    let text_of = |name: &str| -> Option<String> {
        Some(state.property(&states, name).ok()??.to_owned())
    };
    let number_of = |name: &str| -> Option<(u32, u32)> {
        let value: u32 = text_of(name)?.parse().ok()?;
        let max = states
            .definition(block)?
            .into_iter()
            .find(|p| p.name == name)?
            .values
            .iter()
            .filter_map(|v| v.parse::<u32>().ok())
            .max()?;
        Some((value, max))
    };
    let mut push = |key: &str, args: &[&str], role: Role| lines.push((tr(host, key, args), role));

    // Crop growth, as Jade's "Growth: 57%" / "Mature".
    if s::on(host, s::GROWTH)
        && (namespace != "minecraft" || VANILLA_CROPS.contains(&path))
        && let Some((age, max)) = number_of("age")
        && max > 0
    {
        if age >= max {
            push("jade_horizon.mature", &[], Role::Good);
        } else {
            push("jade_horizon.growth", &[&format!("{}%", age * 100 / max)], Role::Info);
        }
    }

    // Block state details: levels, redstone, note blocks…
    if s::on(host, s::BLOCK_STATES) {
        let level = |value: u32, max: u32| (format!("{value} / {max}"), value >= max);
        let mut lvl = |key: &str, prop: &str| {
            if let Some((value, max)) = number_of(prop) {
                let (text, full) = level(value, max);
                push(key, &[&text], if full { Role::Good } else { Role::Info });
            }
        };
        match path {
            "beehive" | "bee_nest" => lvl("jade_horizon.honey", "honey_level"),
            "composter" => lvl("jade_horizon.compost", "level"),
            "respawn_anchor" => lvl("jade_horizon.charges", "charges"),
            "farmland" => lvl("jade_horizon.moisture", "moisture"),
            "turtle_egg" | "sniffer_egg" => lvl("jade_horizon.hatch", "hatch"),
            "redstone_wire" | "daylight_detector" | "target" | "sculk_sensor"
            | "calibrated_sculk_sensor" | "weighted_pressure_plate" => {
                if let Some((power, _)) = number_of("power") {
                    push("jade_horizon.power", &[&power.to_string()], Role::Info);
                }
            }
            "repeater" => {
                if let Some(delay) = text_of("delay") {
                    push("jade_horizon.delay", &[&delay], Role::Info);
                }
            }
            "comparator" => {
                if let Some(mode) = text_of("mode") {
                    push(&format!("jade_horizon.comparator.{mode}"), &[], Role::Info);
                }
            }
            "lever" => {
                let on = text_of("powered").as_deref() == Some("true");
                push(
                    if on { "jade_horizon.on" } else { "jade_horizon.off" },
                    &[],
                    if on { Role::Good } else { Role::Bad },
                );
            }
            "note_block" => {
                if let Some((note, _)) = number_of("note") {
                    let instrument = text_of("instrument").map(|i| words(&i)).unwrap_or_default();
                    let text = format!("{} ({note}) \u{2013} {instrument}", note_name(note));
                    push("jade_horizon.note", &[&text], Role::Info);
                }
            }
            "cake" => {
                if let Some((bites, max)) = number_of("bites") {
                    let left = (max + 1 - bites).to_string();
                    push("jade_horizon.slices", &[&left, &(max + 1).to_string()], Role::Info);
                }
            }
            _ => {}
        }
    }

    // Server-side block entity data.
    if let Some(info) = lock(&BLOCK_INFO).as_ref().filter(|i| [i.x, i.y, i.z] == pos) {
        // The server only answers about blocks with a block entity.
        has_entity = true;
        if s::on(host, s::WORK) {
            if let Some(f) = info.cooking {
                push("jade_horizon.cooking", &[&percent(f)], Role::Info);
            }
            if let Some(f) = info.brewing {
                push("jade_horizon.brewing", &[&percent(f)], Role::Info);
            }
        }
        if s::on(host, s::BLOCK_STATES) {
            if let Some(mob) = &info.spawner {
                push("jade_horizon.spawner", &[&id_name(host, "entity", mob)], Role::Info);
            }
            if let Some(bees) = info.bees {
                push("jade_horizon.bees", &[&bees.to_string()], Role::Info);
            }
            if let Some(record) = &info.record {
                let (ns, disc) = record.split_once(':').unwrap_or(("minecraft", record));
                let song = disc.strip_prefix("music_disc_").unwrap_or(disc);
                let name = translated(host, &format!("jukebox_song.{ns}.{song}"), song);
                push("jade_horizon.record", &[&name], Role::Info);
            }
        }
        if let Some(stored) = info.energy {
            if s::on(host, s::ENERGY) {
                let args = [compact(stored.amount), compact(stored.capacity)];
                push("jade_horizon.energy", &[&args[0], &args[1]], Role::Info);
                energy = Some((stored.amount as f32 / stored.capacity as f32).clamp(0.0, 1.0));
            }
            // The answer may still be about the face looked at a moment ago.
            face_connects =
                stored.face_connects && face.is_some_and(|f| f as u8 == stored.face);
        }
        if s::on(host, s::CONTAINERS) {
            if info.loot {
                push("jade_horizon.loot", &[], Role::Info);
            }
            items = info
                .items
                .iter()
                .filter_map(|i| Some((item_key(host, &i.id)?, i.count)))
                .take(MAX_ITEMS)
                .collect();
        }
    }

    // The inspected face, for modded machines: vanilla blocks don't need it.
    if s::on(host, s::FACE)
        && namespace != "minecraft"
        && has_entity
        && let Some(face) = face
    {
        let name = tr(host, face_key(face), &[]);
        if face_connects {
            push("jade_horizon.face_energy", &[&name], Role::Good);
        } else {
            push("jade_horizon.face", &[&name], Role::Info);
        }
    }

    // Harvestability, for blocks that drop nothing without the right tool.
    if s::on(host, s::HARVEST) && states.requires_correct_tool(state) == Some(true) {
        let held = host
            .local_player()
            .and_then(|p| host.living(p.entity()))
            .and_then(|l| l.hand_item(host, Hand::Main));
        let ok = held
            .as_ref()
            .and_then(|stack| states.is_correct_tool_for_drops(state, stack))
            .unwrap_or(false);
        if ok {
            push("jade_horizon.harvestable", &[], Role::Good);
        } else {
            push("jade_horizon.wrong_tool", &[], Role::Bad);
        }
    }
    if s::on(host, s::MOD_NAME) {
        lines.push((words(namespace), Role::Mod));
    }

    let now = TICKS.load(Ordering::Relaxed);
    let bar = lock(&MINING)
        .filter(|(at, progress, seen)| {
            *at == pos && *progress > 0.0 && now.wrapping_sub(*seen) <= MINING_FRESH
        })
        .map(|(_, progress, _)| progress.min(1.0))
        .filter(|_| s::on(host, s::MINING));

    Tooltip {
        icon: host.block_item(block),
        lines,
        items,
        hearts: None,
        energy,
        bar,
    }
}

fn look_entity(host: &dyn ClientHost, entity: EntityRef) -> Option<Tooltip> {
    let name = entity.name(host).unwrap_or_default();
    let mut lines = vec![(name, Role::Title)];
    let mut items = Vec::new();
    let mut hearts = None;
    let mut has_health = false;
    let info = lock(&ENTITY_INFO);
    if let Some(info) = info.as_ref().filter(|i| i.id.0 as u32 == entity.id()) {
        let mut push =
            |key: &str, args: &[&str], role: Role| lines.push((tr(host, key, args), role));
        if s::on(host, s::HEALTH)
            && let (Some(health), Some(max)) = (info.health, info.max_health)
            && health.is_finite()
            && max.is_finite()
            && max > 0.0
        {
            has_health = true;
            let health = health.clamp(0.0, max);
            let slots = ((max / 2.0).ceil() as usize).max(1);
            if slots <= 2 * HEARTS_PER_ROW {
                hearts = Some(HeartRow { slots, filled: health.ceil() as usize });
            } else {
                push("jade_horizon.health", &[&number(health), &number(max)], Role::Health);
            }
        }
        if s::on(host, s::OWNER)
            && let Some(owner) = &info.owner
        {
            push("jade_horizon.owner", &[owner], Role::Info);
        }
        if s::on(host, s::MOUNTS) {
            if let Some(speed) = info.speed {
                push("jade_horizon.speed", &[&number(speed)], Role::Info);
            }
            if let Some(jump) = info.jump {
                push("jade_horizon.jump", &[&number(jump)], Role::Info);
            }
            if let Some(strength) = info.strength {
                push("jade_horizon.strength", &[&strength.to_string()], Role::Info);
            }
        }
        if s::on(host, s::ANIMALS) {
            match info.age {
                Some(age) if age < 0 => push("jade_horizon.grows_up", &[&duration(-age)], Role::Info),
                Some(age) if age > 0 => {
                    push("jade_horizon.breed_cooldown", &[&duration(age)], Role::Info)
                }
                _ => {}
            }
            if info.in_love.is_some() {
                push("jade_horizon.in_love", &[], Role::Love);
            }
            if let Some(egg) = info.egg.filter(|t| *t > 0) {
                push("jade_horizon.next_egg", &[&duration(egg)], Role::Info);
            }
        }
        if s::on(host, s::VILLAGERS) {
            if let Some(profession) = &info.profession {
                let (ns, job) = profession.split_once(':').unwrap_or(("minecraft", profession));
                let job = translated(host, &format!("entity.{ns}.villager.{job}"), job);
                let level = info
                    .villager_level
                    .map(|l| translated(host, &format!("merchant.level.{l}"), &l.to_string()))
                    .unwrap_or_default();
                push("jade_horizon.villager", &[&job, &level], Role::Info);
            }
            if let Some(time) = info.conversion {
                push("jade_horizon.curing", &[&duration(time)], Role::Good);
            }
        }
        if let Some(fuse) = info.fuse {
            push("jade_horizon.fuse", &[&number(fuse as f32 / 20.0)], Role::Bad);
        }
        if s::on(host, s::EFFECTS) {
            for effect in &info.effects {
                let name = id_name(host, "effect", &effect.id);
                let time = if effect.duration < 0 {
                    "\u{221E}".to_owned()
                } else {
                    duration(effect.duration)
                };
                let text = format!("{name} {} ({time})", roman(effect.amplifier));
                lines.push((text, Role::Info));
            }
        }
        if let Some(item) = &info.item
            && let Some(key) = item_key(host, &item.id)
        {
            items.push((key, item.count));
        }
        if s::on(host, s::MOD_NAME)
            && let Some((namespace, _)) = info.kind.split_once(':')
        {
            lines.push((words(namespace), Role::Mod));
        }
    }
    if !has_health
        && s::on(host, s::HEALTH)
        && let Some(snap) = host.client_living_snapshot(entity)
        && let (Some(health), Some(max)) = (snap.health, snap.max_health)
        && health.is_finite()
        && max.is_finite()
        && max > 0.0
    {
        let health = health.clamp(0.0, max);
        let slots = ((max / 2.0).ceil() as usize).max(1);
        if slots <= 2 * HEARTS_PER_ROW {
            hearts = Some(HeartRow { slots, filled: health.ceil() as usize });
        } else {
            lines.push((tr(host, "jade_horizon.health", &[&number(health), &number(max)]), Role::Health));
        }
    }
    if lines.len() == 1 && lines[0].0.is_empty() && items.is_empty() && hearts.is_none() {
        return None;
    }
    Some(Tooltip {
        icon: None,
        lines,
        items,
        hearts,
        energy: None,
        bar: None,
    })
}

/// An item count as Jade shows it under an icon: 64, 1.2k.
fn count_text(count: i32) -> String {
    if count >= 1000 {
        format!("{}k", number(count as f32 / 1000.0))
    } else {
        count.to_string()
    }
}

struct HeartRow {
    slots: usize,
    filled: usize,
}

impl HeartRow {
    fn width(&self) -> f32 {
        (self.slots.min(HEARTS_PER_ROW) - 1) as f32 * HEART_STEP + HEART_SIZE
    }

    fn height(&self) -> f32 {
        self.slots.div_ceil(HEARTS_PER_ROW) as f32 * LINE
    }

    fn draw(&self, paint: &mut Painter, [x, y]: [f32; 2]) {
        for i in 0..self.slots {
            let at = [
                x + (i % HEARTS_PER_ROW) as f32 * HEART_STEP,
                y + (i / HEARTS_PER_ROW) as f32 * LINE,
            ];
            paint.heart("hud/heart/container", at);
            let sprite = match self.filled.saturating_sub(i * 2) {
                0 => continue,
                1 => "hud/heart/half",
                _ => "hud/heart/full",
            };
            paint.heart(sprite, at);
        }
    }
}

impl Tooltip {
    pub fn draw(&self, host: &dyn ClientHost, draw: &mut dyn DrawContext) {
        const PAD: f32 = 4.0;
        const ICON: f32 = 16.0;
        const CELL: f32 = 18.0;
        const BAR: f32 = 2.0;
        const MARGIN: f32 = 4.0;
        let theme = s::theme(host);
        let scale = s::scale(host);

        let icon_room = if self.icon.is_some() { ICON + 4.0 } else { 0.0 };
        let text_w = self
            .lines
            .iter()
            .map(|(text, _)| draw.text_width(text))
            .fold(0.0, f32::max);
        let heart_room = self.hearts.as_ref().map_or(0.0, HeartRow::height);
        let text_w = text_w.max(self.hearts.as_ref().map_or(0.0, HeartRow::width));
        let text_h = self.lines.len() as f32 * LINE - 1.0 + heart_room;
        let content_h = text_h.max(if self.icon.is_some() { ICON } else { 0.0 });
        let rows = self.items.len().div_ceil(ITEMS_PER_ROW);
        let items_w = self.items.len().min(ITEMS_PER_ROW) as f32 * CELL;
        let items_h = rows as f32 * CELL;
        let items_room = if rows > 0 { items_h + 3.0 } else { 0.0 };
        let bars: Vec<(f32, u32)> = [(self.energy, theme.energy_fill), (self.bar, theme.bar_fill)]
            .into_iter()
            .filter_map(|(progress, fill)| Some((progress?, fill)))
            .collect();
        let bar_room = bars.len() as f32 * (BAR + 3.0);
        let w = (icon_room + text_w).max(items_w) + 2.0 * PAD;
        let h = content_h + items_room + bar_room + 2.0 * PAD;
        let [panel_w, panel_h] = panel_size([w, h], host.millis());

        let [screen_w, _] = draw.size();
        let x = match s::position(host) {
            Position::Center => ((screen_w - panel_w * scale) / 2.0).round(),
            Position::Left => MARGIN,
            Position::Right => (screen_w - panel_w * scale - MARGIN).round(),
        };
        let origin = [x, MARGIN];

        // Clip the incoming content to the animating panel as it grows.
        let clipped = (panel_w < w || panel_h < h)
            && draw.push_clip([x, MARGIN, panel_w * scale, panel_h * scale]).is_ok();

        // The size setting goes through the GUI pose, which applies only inside one `gui_paint`
        // buffer: the frame, the lines and the bar go in one buffer, in box pixels, after a
        // `Push` that moves and scales them. Item icons can't go in a buffer (its `Item` op only
        // draws hotbar slots), so they are drawn on their own at scaled positions and sizes,
        // then a second buffer draws the stack counts over them.
        let mut paint = Painter::new(origin, scale);
        paint.fill([1.0, 0.0, panel_w - 2.0, panel_h], theme.background);
        paint.fill([0.0, 1.0, 1.0, panel_h - 2.0], theme.background);
        paint.fill([panel_w - 1.0, 1.0, 1.0, panel_h - 2.0], theme.background);
        paint.gradient([1.0, 1.0, 1.0, panel_h - 2.0], theme.border_top, theme.border_bottom);
        paint.gradient([panel_w - 2.0, 1.0, 1.0, panel_h - 2.0], theme.border_top, theme.border_bottom);
        paint.fill([1.0, 1.0, panel_w - 2.0, 1.0], theme.border_top);
        paint.fill([1.0, panel_h - 2.0, panel_w - 2.0, 1.0], theme.border_bottom);

        let text_x = PAD + icon_room;
        let text_y = PAD + ((content_h - text_h) / 2.0).round();
        for (i, (text, role)) in self.lines.iter().enumerate() {
            let after_title = if i == 0 { 0.0 } else { heart_room };
            let at = [text_x, text_y + i as f32 * LINE + after_title];
            paint.text(text, at, theme.colour(*role), theme.shadow);
        }

        if let Some(hearts) = &self.hearts {
            hearts.draw(&mut paint, [text_x, text_y + LINE]);
        }

        let items_y = PAD + content_h + 3.0;
        for (i, (progress, fill)) in bars.into_iter().enumerate() {
            let bar_y = items_y + items_room + i as f32 * (BAR + 3.0);
            let bar_w = w - 2.0 * PAD;
            paint.fill([PAD, bar_y, bar_w, BAR], theme.bar_back);
            paint.fill([PAD, bar_y, (bar_w * progress).round(), BAR], fill);
        }
        paint.finish(draw);

        // Icons: box pixels → screen pixels by hand.
        let on_screen = |[bx, by]: [f32; 2]| [origin[0] + bx * scale, origin[1] + by * scale];
        if let Some(icon) = self.icon {
            let icon_y = PAD + ((content_h - ICON) / 2.0).round();
            draw.item(icon, on_screen([PAD, icon_y]), ICON * scale);
        }
        let cell = |i: usize| {
            let cx = PAD + (i % ITEMS_PER_ROW) as f32 * CELL + 1.0;
            let cy = items_y + (i / ITEMS_PER_ROW) as f32 * CELL + 1.0;
            [cx, cy]
        };
        for (i, (key, _)) in self.items.iter().enumerate() {
            draw.item(*key, on_screen(cell(i)), ICON * scale);
        }
        // Counts over the icons, bottom-right as vanilla's.
        if self.items.iter().any(|(_, count)| *count > 1) {
            let mut counts = Painter::new(origin, scale);
            for (i, (_, count)) in self.items.iter().enumerate() {
                if *count > 1 {
                    let [cx, cy] = cell(i);
                    let label = count_text(*count);
                    let lw = draw.text_width(&label);
                    counts.text(&label, [cx + ICON + 1.0 - lw, cy + 9.0], 0xFFFF_FFFF, true);
                }
            }
            counts.finish(draw);
        }
        if clipped {
            let _ = draw.pop_clip();
        }
    }
}

/// One `gui_paint` buffer drawn in box pixels: it opens with a pose that moves the box to
/// `origin` (screen pixels) and scales it, and closes the pose at the end.
struct Painter {
    ops: Vec<GuiDraw>,
}

impl Painter {
    fn new(origin: [f32; 2], scale: f32) -> Self {
        Self {
            ops: vec![GuiDraw::Push(vec![
                PoseOp::Translate(origin[0], origin[1]),
                PoseOp::Scale(scale, scale),
            ])],
        }
    }
    /// `[x, y, w, h]` → the op's sorted corners.
    fn corners([x, y, w, h]: [f32; 4]) -> [i32; 4] {
        let r = |v: f32| v.round() as i32;
        [r(x), r(y), r(x + w), r(y + h)]
    }
    fn fill(&mut self, rect: [f32; 4], color: u32) {
        let [x0, y0, x1, y1] = Self::corners(rect);
        self.ops.push(GuiDraw::Fill { x0, y0, x1, y1, color });
    }
    fn gradient(&mut self, rect: [f32; 4], top: u32, bottom: u32) {
        let [x0, y0, x1, y1] = Self::corners(rect);
        self.ops.push(GuiDraw::FillGradient { x0, y0, x1, y1, top, bottom });
    }
    fn text(&mut self, text: &str, [x, y]: [f32; 2], color: u32, shadow: bool) {
        self.ops.push(GuiDraw::Text {
            text: Text::literal(text),
            x: x.round() as i32,
            y: y.round() as i32,
            color,
            shadow,
        });
    }
    fn heart(&mut self, sprite: &'static str, [x, y]: [f32; 2]) {
        self.ops.push(GuiDraw::Sprite {
            sprite: sprite.into(),
            x: x.round() as i32,
            y: y.round() as i32,
            w: HEART_SIZE as i32,
            h: HEART_SIZE as i32,
            region: None,
            color: u32::MAX,
            blend: Blend::Textured,
        });
    }
    fn finish(mut self, draw: &mut dyn DrawContext) {
        self.ops.push(GuiDraw::Pop);
        // A refusal (text too deep) would only drop this frame's tooltip.
        let _ = draw.gui_paint(&self.ops);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faces_match_their_normal() {
        assert_eq!(face_of([0, 1, 0]), Some(Direction::Up));
        assert_eq!(face_of([0, 0, -1]), Some(Direction::North));
        assert_eq!(face_of([0, 0, 0]), None);
        for (index, face) in Direction::ALL.into_iter().enumerate() {
            assert_eq!(face_of(face.normal()), Some(face));
            // The index the client sends is the one the server reads.
            assert_eq!(face as usize, index);
        }
    }

    #[test]
    fn counts_shorten_past_a_thousand() {
        assert_eq!(count_text(64), "64");
        assert_eq!(count_text(1234), "1.2k");
        assert_eq!(count_text(2000), "2k");
    }
}
