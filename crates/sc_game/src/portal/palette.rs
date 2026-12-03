//! Data-driven block & state lookup cache for Nether & End portals.
//!
//! Resolves runtime hashes from `BlockStateRegistry`, `BlockComponentFlags`, and
//! `BlockJsonRegistry` into a compact, lock-free immutable snapshot that both
//! ECS tick systems and background portal-planning workers can query safely.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use sc_block::block_json::{BlockJsonRegistry, BlockJsonSnapshot, PortalCompiled};
use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags, BlockPropertyValue};
use sc_nbt::NbtValue;
use sc_world::block_dictionary::air_runtime_id;
use sc_world::chunk::BlockRuntimeId;
use sc_world::leveldb::block_hash::block_state_hash;

/// Cardinal orientation stored in `"minecraft:cardinal_direction"` of `minecraft:end_portal_frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameFacing {
    North,
    South,
    East,
    West,
}

impl FrameFacing {
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "north" => Some(Self::North),
            "south" => Some(Self::South),
            "east" => Some(Self::East),
            "west" => Some(Self::West),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::North => "north",
            Self::South => "south",
            Self::East => "east",
            Self::West => "west",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EndPortalFrameState {
    pub eye_bit: bool,
    pub facing: FrameFacing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PortalBlockAxis {
    X,
    Z,
    Unknown,
}

/// Immutable, lock-free lookup snapshot for portal block semantics.
#[derive(Clone, Debug)]
pub struct PortalPalette {
    pub air: BlockRuntimeId,
    pub obsidian: BlockRuntimeId,
    pub fire: Option<BlockRuntimeId>,
    pub nether_portal_x: Option<BlockRuntimeId>,
    pub nether_portal_z: Option<BlockRuntimeId>,
    pub nether_portal_unknown: Option<BlockRuntimeId>,
    pub end_portal: Option<BlockRuntimeId>,
    pub nether_portal_states: HashMap<u32, PortalBlockAxis>,
    pub nether_frame_blocks: HashSet<u32>,
    pub end_portal_frames: HashMap<u32, EndPortalFrameState>,
    pub end_portal_frame_by_props: HashMap<(bool, FrameFacing), BlockRuntimeId>,
    pub replaceable_non_liquid: HashSet<u32>,
    pub solid_blocks: HashSet<u32>,
    pub liquid_blocks: HashSet<u32>,
    /// Data-driven `sc:portal` definitions indexed by block runtime hash.
    pub portal_blocks: HashMap<u32, Arc<PortalCompiled>>,
    /// Portal block states keyed by `(portal.kind, PortalBlockAxis)` (plus fallback unknown/default).
    pub portal_states_by_kind: HashMap<(Box<str>, PortalBlockAxis), BlockRuntimeId>,
    /// Valid frame block hashes grouped by block identifier (e.g. `"minecraft:obsidian"`, custom frame blocks).
    pub frame_blocks_by_id: HashMap<Box<str>, HashSet<u32>>,
    /// Default runtime id for each declared frame block identifier.
    pub default_frame_hashes: HashMap<Box<str>, BlockRuntimeId>,
}

impl PortalPalette {
    pub fn from_registries(
        registry: &BlockStateRegistry,
        flags_table: Option<&BlockComponentFlags>,
        snapshot: Option<&BlockJsonSnapshot>,
    ) -> Self {
        let mut air = BlockRuntimeId(air_runtime_id());
        if let Some(id) = registry.air_state_id().and_then(|s| registry.runtime_id(s)) {
            air = id;
        }

        let obsidian = registry
            .state_of("minecraft:obsidian", &[])
            .and_then(|s| registry.runtime_id(s))
            .or_else(|| snapshot.and_then(|s| s.default_hash("minecraft:obsidian")).map(BlockRuntimeId))
            .unwrap_or_else(|| BlockRuntimeId(block_state_hash("minecraft:obsidian", None)));

        let fire = registry
            .state_of("minecraft:fire", &[("age", BlockPropertyValue::Int(0))])
            .and_then(|s| registry.runtime_id(s))
            .or_else(|| snapshot.and_then(|s| s.default_hash("minecraft:fire")).map(BlockRuntimeId));

        let resolve_portal_axis = |axis: &str| -> Option<BlockRuntimeId> {
            registry
                .state_of(
                    "minecraft:portal",
                    &[("portal_axis", BlockPropertyValue::Enum(Arc::from(axis)))],
                )
                .and_then(|s| registry.runtime_id(s))
                .or_else(|| {
                    snapshot
                        .and_then(|s| s.find_state_hash("minecraft:portal", &[("portal_axis", axis)]))
                        .map(BlockRuntimeId)
                })
        };

        let nether_portal_x = resolve_portal_axis("x");
        let nether_portal_z = resolve_portal_axis("z");
        let nether_portal_unknown = resolve_portal_axis("unknown");

        let end_portal = registry
            .state_of("minecraft:end_portal", &[])
            .and_then(|s| registry.runtime_id(s))
            .or_else(|| snapshot.and_then(|s| s.default_hash("minecraft:end_portal")).map(BlockRuntimeId));

        let mut nether_portal_states = HashMap::new();
        if let Some(id) = nether_portal_x {
            nether_portal_states.insert(id.0, PortalBlockAxis::X);
        }
        if let Some(id) = nether_portal_z {
            nether_portal_states.insert(id.0, PortalBlockAxis::Z);
        }
        if let Some(id) = nether_portal_unknown {
            nether_portal_states.insert(id.0, PortalBlockAxis::Unknown);
        }

        let mut nether_frame_blocks = HashSet::new();
        nether_frame_blocks.insert(obsidian.0);

        let mut end_portal_frames = HashMap::new();
        let mut end_portal_frame_by_props = HashMap::new();
        let mut replaceable_non_liquid = HashSet::new();
        replaceable_non_liquid.insert(air.0);
        if let Some(fire_id) = fire {
            replaceable_non_liquid.insert(fire_id.0);
        }

        let mut solid_blocks = HashSet::new();
        solid_blocks.insert(obsidian.0);
        let mut liquid_blocks = HashSet::new();

        let has_flags = flags_table.is_some_and(|ft| !ft.is_empty());

        for state in registry.states_snapshot() {
            let name = state.name.as_ref();
            if name == "minecraft:obsidian" {
                nether_frame_blocks.insert(state.hash);
                solid_blocks.insert(state.hash);
            } else if name == "minecraft:portal" {
                let axis = extract_str_prop(&state.states, "portal_axis")
                    .and_then(|s| match s {
                        "x" => Some(PortalBlockAxis::X),
                        "z" => Some(PortalBlockAxis::Z),
                        "unknown" => Some(PortalBlockAxis::Unknown),
                        _ => None,
                    })
                    .unwrap_or(PortalBlockAxis::Unknown);
                nether_portal_states.insert(state.hash, axis);
            } else if name == "minecraft:fire" || name == "minecraft:soul_fire" {
                replaceable_non_liquid.insert(state.hash);
            } else if name == "minecraft:end_portal_frame" {
                if let Some((eye, facing)) = extract_end_frame_props(&state.states) {
                    end_portal_frames.insert(state.hash, EndPortalFrameState { eye_bit: eye, facing });
                    end_portal_frame_by_props
                        .entry((eye, facing))
                        .or_insert(BlockRuntimeId(state.hash));
                }
            } else if matches!(
                name,
                "minecraft:water"
                    | "minecraft:flowing_water"
                    | "minecraft:lava"
                    | "minecraft:flowing_lava"
            ) {
                liquid_blocks.insert(state.hash);
            }

            if has_flags {
                if let Some(ft) = flags_table {
                    if let Some(dense) = registry.by_runtime_id(BlockRuntimeId(state.hash)) {
                        if ft.has(dense, flags::LIQUID) {
                            liquid_blocks.insert(state.hash);
                        } else if ft.has(dense, flags::IS_AIR) || ft.has(dense, flags::REPLACEABLE)
                        {
                            replaceable_non_liquid.insert(state.hash);
                        }
                        if ft.has(dense, flags::SOLID) && !ft.has(dense, flags::LIQUID) {
                            solid_blocks.insert(state.hash);
                        }
                    }
                }
            } else if !replaceable_non_liquid.contains(&state.hash)
                && !liquid_blocks.contains(&state.hash)
                && !nether_portal_states.contains_key(&state.hash)
                && Some(BlockRuntimeId(state.hash)) != end_portal
                && name != "minecraft:air"
            {
                solid_blocks.insert(state.hash);
            }
        }

        // Fill end portal frame variants from JSON snapshot if the state registry didn't load full palette.
        if let Some(snap) = snapshot {
            for &eye in &[false, true] {
                let eye_str = if eye { "true" } else { "false" };
                for &facing in &[
                    FrameFacing::North,
                    FrameFacing::South,
                    FrameFacing::East,
                    FrameFacing::West,
                ] {
                    if end_portal_frame_by_props.contains_key(&(eye, facing)) {
                        continue;
                    }
                    if let Some(h) = snap.find_state_hash(
                        "minecraft:end_portal_frame",
                        &[
                            ("end_portal_eye_bit", eye_str),
                            ("minecraft:cardinal_direction", facing.as_str()),
                        ],
                    ) {
                        end_portal_frames.insert(
                            h,
                            EndPortalFrameState {
                                eye_bit: eye,
                                facing,
                            },
                        );
                        end_portal_frame_by_props.insert((eye, facing), BlockRuntimeId(h));
                    }
                }
            }
        }

        // Fill data-driven `sc:portal` definitions and custom frame/axis mappings from snapshot & flags.
        let mut portal_blocks: HashMap<u32, Arc<PortalCompiled>> = HashMap::new();
        let mut portal_states_by_kind: HashMap<(Box<str>, PortalBlockAxis), BlockRuntimeId> =
            HashMap::new();
        let mut frame_block_names: HashSet<Box<str>> = HashSet::new();
        frame_block_names.insert(Box::from("minecraft:obsidian"));

        if let Some(snap) = snapshot {
            for (idx, maybe_portal) in snap.portals.iter().enumerate() {
                let Some(portal) = maybe_portal else {
                    continue;
                };
                let Some(st) = snap.state(idx as u32) else {
                    continue;
                };
                portal_blocks.insert(st.hash, Arc::clone(portal));
                if let Some(spec) = &portal.link_spec {
                    frame_block_names.insert(spec.frame_block.clone());
                }
                let kind_key: Box<str> = portal.kind.clone();
                let axis_prop_name = portal
                    .link_spec
                    .as_ref()
                    .and_then(|s| s.axis_property.as_deref());
                let axis = axis_prop_name
                    .and_then(|prop| {
                        st.props.iter().find_map(|(k, v)| {
                            if k == prop {
                                Some(match v.to_nbt() {
                                    NbtValue::String(ref s) if s == "x" => PortalBlockAxis::X,
                                    NbtValue::String(ref s) if s == "z" => PortalBlockAxis::Z,
                                    _ => PortalBlockAxis::Unknown,
                                })
                            } else {
                                None
                            }
                        })
                    })
                    .unwrap_or(PortalBlockAxis::Unknown);
                portal_states_by_kind
                    .entry((kind_key, axis))
                    .or_insert(BlockRuntimeId(st.hash));
            }
            if has_flags {
                if let Some(ft) = flags_table {
                    for state in registry.states_snapshot() {
                        if let Some(dense) = registry.by_runtime_id(BlockRuntimeId(state.hash)) {
                            if ft.has(dense, flags::PORTAL) {
                                if let Some(portal) = snap.portal_arc_of(dense.0) {
                                    portal_blocks.insert(state.hash, Arc::clone(portal));
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut frame_blocks_by_id: HashMap<Box<str>, HashSet<u32>> = HashMap::new();
        let mut default_frame_hashes: HashMap<Box<str>, BlockRuntimeId> = HashMap::new();
        if let Some(snap) = snapshot {
            for name in &frame_block_names {
                if let Some(h) = snap.default_hash(name) {
                    frame_blocks_by_id.entry(name.clone()).or_default().insert(h);
                    default_frame_hashes.insert(name.clone(), BlockRuntimeId(h));
                }
            }
        }
        for state in registry.states_snapshot() {
            if frame_block_names.contains(state.name.as_ref()) {
                let name: Box<str> = Box::from(state.name.as_ref());
                frame_blocks_by_id
                    .entry(name.clone())
                    .or_default()
                    .insert(state.hash);
                default_frame_hashes
                    .entry(name)
                    .or_insert(BlockRuntimeId(state.hash));
            }
        }
        frame_blocks_by_id
            .entry(Box::from("minecraft:obsidian"))
            .or_default()
            .extend(nether_frame_blocks.iter().copied());
        default_frame_hashes
            .entry(Box::from("minecraft:obsidian"))
            .or_insert(obsidian);

        Self {
            air,
            obsidian,
            fire,
            nether_portal_x,
            nether_portal_z,
            nether_portal_unknown,
            end_portal,
            nether_portal_states,
            nether_frame_blocks,
            end_portal_frames,
            end_portal_frame_by_props,
            replaceable_non_liquid,
            solid_blocks,
            liquid_blocks,
            portal_blocks,
            portal_states_by_kind,
            frame_blocks_by_id,
            default_frame_hashes,
        }
    }

    pub fn from_world(world: &sc_ecs::world::World) -> Arc<Self> {
        let registry_guard = world.get_resource::<BlockStateRegistry>();
        let default_registry = BlockStateRegistry::default();
        let registry = registry_guard.as_deref().unwrap_or(&default_registry);
        let flags_guard = world.get_resource::<BlockComponentFlags>();
        let snapshot = world
            .get_resource::<BlockJsonRegistry>()
            .and_then(|r| r.get());
        Arc::new(Self::from_registries(
            registry,
            flags_guard.as_deref(),
            snapshot.as_deref(),
        ))
    }

    #[inline]
    pub fn is_air(&self, id: BlockRuntimeId) -> bool {
        id == self.air || id.0 == air_runtime_id()
    }

    #[inline]
    pub fn is_replaceable_non_liquid(&self, id: BlockRuntimeId) -> bool {
        self.is_air(id) || self.replaceable_non_liquid.contains(&id.0)
    }

    #[inline]
    pub fn is_nether_frame(&self, id: BlockRuntimeId) -> bool {
        self.nether_frame_blocks.contains(&id.0)
    }

    #[inline]
    pub fn is_nether_portal(&self, id: BlockRuntimeId) -> bool {
        self.nether_portal_states.contains_key(&id.0)
    }

    #[inline]
    pub fn nether_portal_axis(&self, id: BlockRuntimeId) -> Option<PortalBlockAxis> {
        self.nether_portal_states.get(&id.0).copied()
    }

    #[inline]
    pub fn is_end_portal(&self, id: BlockRuntimeId) -> bool {
        self.end_portal == Some(id)
    }

    #[inline]
    pub fn end_portal_frame_state(&self, id: BlockRuntimeId) -> Option<EndPortalFrameState> {
        self.end_portal_frames.get(&id.0).copied()
    }

    #[inline]
    pub fn end_portal_frame_id(&self, eye_bit: bool, facing: FrameFacing) -> Option<BlockRuntimeId> {
        self.end_portal_frame_by_props
            .get(&(eye_bit, facing))
            .copied()
    }

    #[inline]
    pub fn is_solid_ground(&self, id: BlockRuntimeId) -> bool {
        self.solid_blocks.contains(&id.0) && !self.liquid_blocks.contains(&id.0)
    }

    #[inline]
    pub fn is_liquid(&self, id: BlockRuntimeId) -> bool {
        self.liquid_blocks.contains(&id.0)
    }

    #[inline]
    pub fn portal_of(&self, id: BlockRuntimeId) -> Option<&Arc<PortalCompiled>> {
        self.portal_blocks.get(&id.0)
    }

    #[inline]
    pub fn is_any_portal(&self, id: BlockRuntimeId) -> bool {
        self.portal_blocks.contains_key(&id.0)
            || self.is_nether_portal(id)
            || self.is_end_portal(id)
    }

    #[inline]
    pub fn is_portal_of_kind(&self, id: BlockRuntimeId, kind: &str) -> bool {
        if let Some(p) = self.portal_of(id) {
            return p.kind.as_ref() == kind;
        }
        match kind {
            "nether" => self.is_nether_portal(id),
            "end" => self.is_end_portal(id),
            _ => false,
        }
    }

    #[inline]
    pub fn is_frame_block(&self, frame_block: &str, id: BlockRuntimeId) -> bool {
        self.frame_blocks_by_id
            .get(frame_block)
            .is_some_and(|set| set.contains(&id.0))
            || (frame_block == "minecraft:obsidian" && self.is_nether_frame(id))
    }

    #[inline]
    pub fn frame_block_default(&self, frame_block: &str) -> BlockRuntimeId {
        self.default_frame_hashes
            .get(frame_block)
            .copied()
            .unwrap_or(self.obsidian)
    }

    #[inline]
    pub fn portal_state_for_kind(&self, kind: &str, axis: PortalBlockAxis) -> Option<BlockRuntimeId> {
        self.portal_states_by_kind
            .get(&(Box::from(kind), axis))
            .or_else(|| self.portal_states_by_kind.get(&(Box::from(kind), PortalBlockAxis::Unknown)))
            .copied()
            .or_else(|| {
                if kind == "nether" {
                    match axis {
                        PortalBlockAxis::X => self.nether_portal_x.or(self.nether_portal_unknown),
                        PortalBlockAxis::Z => self.nether_portal_z.or(self.nether_portal_unknown),
                        PortalBlockAxis::Unknown => self.nether_portal_unknown.or(self.nether_portal_x),
                    }
                } else {
                    None
                }
            })
    }
}

/// Cache wrapper invalidated automatically whenever the underlying block registry
/// grows or JSON snapshot reloads.
#[derive(Default)]
pub struct CachedPortalPalette {
    key: Option<(usize, usize, usize)>,
    palette: Option<Arc<PortalPalette>>,
}

impl CachedPortalPalette {
    pub fn get_or_build(&mut self, world: &sc_ecs::world::World) -> Arc<PortalPalette> {
        let state_count = world
            .get_resource::<BlockStateRegistry>()
            .map(|r| r.state_count())
            .unwrap_or(0);
        let flags_len = world
            .get_resource::<BlockComponentFlags>()
            .map(|r| r.len())
            .unwrap_or(0);
        let snapshot_ptr = world
            .get_resource::<BlockJsonRegistry>()
            .and_then(|r| r.get())
            .map(|arc| Arc::as_ptr(&arc) as usize)
            .unwrap_or(0);
        let next_key = (state_count, flags_len, snapshot_ptr);
        if self.key == Some(next_key) {
            if let Some(p) = &self.palette {
                return Arc::clone(p);
            }
        }
        let built = PortalPalette::from_world(world);
        self.key = Some(next_key);
        self.palette = Some(Arc::clone(&built));
        built
    }
}

fn extract_str_prop<'a>(
    states: &'a Option<sc_nbt::compound::CompoundNbt>,
    key: &str,
) -> Option<&'a str> {
    let map = states.as_ref()?;
    match map.get(key)? {
        NbtValue::String(s) => Some(s.as_str()),
        _ => None,
    }
}

fn extract_end_frame_props(
    states: &Option<sc_nbt::compound::CompoundNbt>,
) -> Option<(bool, FrameFacing)> {
    let map = states.as_ref()?;
    let eye = match map.get("end_portal_eye_bit")? {
        NbtValue::Byte(b) => *b != 0,
        NbtValue::Int(i) => *i != 0,
        NbtValue::String(s) => s == "true" || s == "1",
        _ => false,
    };
    let facing = match map.get("minecraft:cardinal_direction")? {
        NbtValue::String(s) => FrameFacing::from_str(s.as_str())?,
        _ => return None,
    };
    Some((eye, facing))
}
