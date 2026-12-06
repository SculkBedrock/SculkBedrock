# AGENTS.md — Project Charter and Collaborator Handbook

> **Audience:** every AI agent working in this repository, and every human contributor.
> **Status:** this file is the **top-level constraint** on architecture and collaboration. If code,
> comments, issues, or verbal descriptions conflict with this file, this file wins. If the charter
> itself must change, change this file first, explain why, then change the code.
> **Companions:** [`CONTRIBUTING.md`](CONTRIBUTING.md) (process, environment, commit rules) and
> [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).

---

## 0. Read This First: Workspace Discipline (Rule 0)

This section comes before every architecture rule. Violating it usually causes irreversible damage.

1. **Preserve the user's changes.** The working tree may contain uncommitted work unrelated to your
   task (refactors, experiments, data files). **Never** run `git reset --hard`, `git checkout -- .`,
   `git clean -fd`, or bulk-delete untracked files.
2. **Do not delete what is not yours.** Do not remove `worlds/`, `logs/`, `version_packs/`,
   `plugins/`, `.git/`, `.fetch/`, `.tools/`, or similar directories.
3. **No destructive external actions.** Do not push, modify remote branches, open issues/comments, or
   upload data unless the user explicitly asks.
4. **Do not run the server or the full integration suite** unless the task requires it. The default
   verification is incremental `cargo check` plus targeted unit tests.
5. **Do not guess.** When parameters, data, or context are missing, read the code/config/call sites
   first. If it is still unclear, report "unknown" explicitly. Never invent APIs, fields, or
   protocol layouts.
6. **No silent degradation.** Any "if not found, return a default/air/empty table" path needs an
   explicit justification and a log entry; otherwise make it an error.
7. **Minimize the diff.** Do not reformat whole files, rename unrelated symbols, or bump unrelated
   dependencies.
8. **Reports must be checkable.** State which files changed, why, which commands ran, what the
   results were, and what risks remain.
9. **Distinguish four states.** "Target design / proposal / implemented / verified" are four
   different things. Never use a design description as evidence of implementation. Read the code,
   tests, and call sites before describing behavior. This file describes the **target
   architecture**; it does not mean everything here is implemented.
10. **Do not restore merged or deleted historical material.** Old design material has been
    consolidated. Do not recreate or restore it unless the user explicitly asks.
11. **AI output is a draft, not an author.** You may use generative tools, but you must read,
    verify, compile, and test every line you submit. Pure vibe coding is prohibited (see §15).

---

## 1. The Project in One Paragraph and Its Invariants

SculkBedrock is a Minecraft: Bedrock Edition server written in Rust. It pursues three things at
once:

1. **Protocol and save correctness.** Bedrock wire formats, LevelDB key spaces, and unknown-NBT
   round-tripping must not drift because of a refactor.
2. **Spatial parallelism.** Independent regions tick in parallel on multiple cores instead of
   funneling all game state through one submitter thread.
3. **Data-driven definitions.** Blocks, items, dimensions, and generation rules come from
   version-pack data and compile into immutable snapshots; code provides mechanisms only.

Four invariants follow (every rule below is an expansion of them):

- **One object has exactly one authoritative owner at a time.**
- **Workers prepare results; owners publish state.**
- **Pass values across boundaries, never shared mutable references.**
- **Every queue, cache, and wait has a bound and a terminal state.**

---

## 2. The Twelve Architecture Rules

> Other design and review material references these as "rule 1…12". **The numbering must not be
> reordered.** Append new rules as 13, 14, …; never insert into the middle.
> AI-assisted work is allowed and encouraged, but is governed by §15 and rule 0.11.

| # | Rule | One-line test |
|---|---|---|
| 1 | Region ownership is the concurrency boundary | Whoever mutates an object must own it |
| 2 | No global single-thread submitter | A new global serialization point needs measurement and justification |
| 3 | A Region is not a thread, and not a separate World | Do not copy threads/Worlds/Apps without evidence |
| 4 | Workers prepare; owners publish | Async results carry identity and are validated by the owner |
| 5 | Cross-Region communication uses bounded value messages | No shared mutable references, no unbounded delivery |
| 6 | Keep the game/network boundary | Game code does not know packets; network code does not write the world |
| 7 | Data-driven definitions and dense tables | Static capabilities come from packs; hot paths index arrays |
| 8 | Protocol and persistence formats are compatibility contracts | Do not change wire/key-space/NBT without analysis and tests |
| 9 | Determinism and generator identity | Same seed + same descriptor = same result; no silent terrain changes |
| 10 | Critical facts need bounded, reliable paths | ECS Events are not reliable queues |
| 11 | Every queue, cache, and worker has limits | Saturation returns Busy; no unbounded spawn |
| 12 | Plugins respect ownership and lifecycle | Plugins cannot bypass owners or be unloaded while live |

---

### Rule 1 · Region ownership is the concurrency boundary

**Requirements**

- Chunks/columns, blocks inside them, block entities, entities, inventories, connections, and
  database instances all belong to an owner.
- Mutations go through the owner's local command path; on commit, re-validate `owner epoch`,
  `expected state/generation`, and permissions.
- A neighbor halo may be a **read-only snapshot or notification scope** only. It must never become
  a dual-write region.

**Why:** `Arc<RwLock<T>>` guarantees memory exclusion, not business write permission. Two regions
"legally" writing the same chunk can still produce irreproducible ordering and save corruption,
even without a data race.

**Anti-pattern**

```rust
// ❌ Pseudocode: a worker or arbitrary system writing someone else's column
let mut column = world.get_column_mut(key); // no owner validation
column.set_block(pos, state);
```

**Correct**

```rust
// ✅ Enqueue only; the chunk's owner validates and commits during its local tick
queue.push(BlockChange {
    world_id,
    position,
    layer: 0,
    state,
    cause: BlockChangeCause::Plugin,
    flags: update_flags::DEFAULT,
});
```

**Self-check:** Whose tick does this code run in? Why is it the owner of this object? If you cannot
answer, it is wrong.

---

### Rule 2 · No global single-thread submitter

**Requirements**

- Do not introduce an architecture where every world mutation passes through one global queue or
  thread.
- A global FIFO is allowed only as a transitional implementation, and must be replaceable by
  `RegionCommandQueue[RegionId]`.
- The root `Update` handles the control plane only (lifecycle, routing, announcements, reconcile).
  It does not run server-wide gameplay ticks.

**Why:** A global submitter collapses parallelism back to one and lets one slow region block every
other region.

**Anti-pattern:** For "simplicity", putting every block change into one `GlobalBlockQueue` applied
by a root system each tick.

**Correct:** Region-local sequence numbers and local commits; cross-region operations go through a
transaction coordinator (rule 5).

---

### Rule 3 · A Region is not a thread, and not a separate World

**Requirements**

- A Region is an **ownership and scheduling unit**, driven by a bounded worker pool, not one OS
  thread per Region.
- Do not copy each Region into an independent `World` / `App` / plugin set without evidence.
- Partition hot storage by shard only when a profile shows global locks or full-table scans are the
  bottleneck.

**Why:** Copying a `World` drags in cross-world EntityIds, component migration, resource
initialization, plugin scoping, stale-handle fencing, and a pile of related problems. Introducing
that before measurement trades complexity for imagined performance.

**Correct:** Start with a fixed shard grid, owner index, and local queues to eliminate global
commits; partition later based on measurements.

---

### Rule 4 · Workers prepare; owners publish

**Requirements**

- IO, terrain generation, encoding, and path search may run on workers, but they return **private
  results** only.
- Results must carry identity: `WorldInstanceId`, `owner epoch`, `column incarnation`,
  `content generation`, `JobAttemptId`, `ConnectionSession`, and similar.
- The owner validates identity before publishing authoritative state. Stale results only release
  their own permits.

**Why:** An async result without identity can "come back to life" after a world reopen, chunk
reload, or player reconnect, overwriting newer state.

**Anti-pattern**

```rust
// ❌ Pseudocode: write the world as soon as the task completes
spawn(async move {
    let chunk = generate(key).await;
    world.insert_chunk(key, chunk);
});
```

**Correct**

```rust
// ✅ Results carry identity; publish only after validation in the owner's tick
struct Generated {
    world_instance: WorldInstanceId,
    column: ChunkKey,
    incarnation: u128,
    generation: u64,
    data: ChunkColumn,
}

fn publish_generated(world: &World, job: Generated) {
    // Owner validation: instance, incarnation, and generation must all match.
    // Otherwise drop the result and release its permit without touching current state.
}
```

---

### Rule 5 · Cross-Region communication uses bounded value messages

**Requirements**

- Send **values** (cloneable data). Do not send `&mut`, lock guards, or `Arc<Mutex<...>>` for the
  receiver to mutate.
- Messages include: `operation_id`, from/to, `target_epoch`, `required_revision`, deadline,
  priority, and estimated bytes.
- The receiver re-validates owner, version, and permissions in its own tick.
- Multi-party operations use a reservation + commit/abort state machine and never hold cross-region
  locks. Correctness must **not depend on thread completion order**.

**Why:** Cross-region locks couple two regions' ticks, so one slow region slows everything.
Passing references makes ownership meaningless.

**Anti-pattern:** `region_bus.send(Arc::clone(&other_region.chunk))`, with the receiver mutating it
directly.

**Correct:** Send `EntityTransferRequest { operation_id, entity, from, to, epoch }`; the target
replies `Accepted`, the source fences, and the owner epoch advances.

---

### Rule 6 · Keep the game/network boundary

**Requirements**

- The network domain owns wire decode/encode, connection state, compression/encryption, and delivery
  ordering. It **never directly writes authoritative world state**.
- The game domain owns rules and intents. It **never imports concrete packet structs**.
- Game output uses protocol-independent `NetworkIntent`; the network layer translates it per
  connection `ProtocolProfile`.
- World logic must run without networking.

**Why:** Protocols change; gameplay should not be rewritten with them. The network layer should not
know whether a chest should open or be rejected.

**Anti-pattern**

```rust
// ❌ Constructing and sending a packet inside a game system
let packet = UpdateBlock { .. };
connection.send(packet);
```

**Correct**

```rust
use sc_game::net::intent::{NetworkIntent, UpdateBlock};

// ✅ The game domain publishes intents only; the network layer owns encoding,
// recipient routing, and ordered admission.
outbox.push(NetworkIntent::UpdateBlock(UpdateBlock {
    world_id,
    dimension,
    incarnation,
    generation,
    x,
    y,
    z,
    runtime_id,
    flags,
    layer,
}))?;
```

---

### Rule 7 · Data-driven definitions and dense tables

**Requirements**

- Blocks, items, dimensions, and generation rules come from version-pack JSON. Code **must not
  hard-code** concrete block names, item names, or dimension ids.
- Parsing, validation, and compilation happen at load time. Runtime reads an
  `Arc<immutable snapshot>`.
- Static capabilities compile into **fixed dense columns** addressed by `BlockStateId`; hot paths
  only index arrays.
- Instance state (inventories, furnace progress, unknown NBT) goes into BlockEntity ECS entities.
- **Three IDs must not be mixed:** item IDs, `BlockRuntimeId` (protocol/save identity), and the
  internal dense `BlockStateId`.
- Missing data fails explicitly, or falls back explicitly and logs. Never "give it stone
  properties".

**Why:** Data-driven definitions make packs replaceable and servers customizable; dense columns
remove string and hash overhead from hot paths.

**Anti-pattern**

```rust
// ❌ The mechanics layer naming a concrete block
if name == "minecraft:water" { /* ... */ }
```

**Correct**

```rust
// ✅ Read the capability from a compiled column
let liquid = snapshot.liquid_of(state_id.0); // Option<&str>
if liquid.is_some() { /* ... */ }
```

**Self-check:** If the version pack is replaced with a different version, does this code still work?

---

### Rule 8 · Protocol and persistence formats are compatibility contracts

**Requirements**

- Bedrock wire layouts, packet ids, and login order follow the target protocol version's
  fixtures/captures, never memory.
- LevelDB keys, sub-chunk palette encoding, the `version` field, and NBT layout are not changed
  without a migration plan and validation.
- Unknown NBT must be preserved verbatim and written back (round-trip).
- New packets/fields need golden round-trip tests; breaking changes need a version bump or a
  compatibility path.
- Do not pass off "disable the packet during development / weaken validation" as support.

**Why:** Saves and clients do not upgrade because you refactored. One silent key-space change is one
lost map.

**Anti-pattern:** For "consistency", changing `ChunkKey.dimension` from 0/1/2 to custom enum
ordinals.

**Correct:** Keep the three native dimensions at 0/1/2; custom dimensions use an isolated storage
namespace (`SplitDb`) and never pollute the vanilla key space.

---

### Rule 9 · Determinism and generator identity

**Requirements**

- The same seed plus the same generator descriptor (algorithm version, data fingerprint,
  configuration) must produce **bit-identical** output.
- Random streams must not depend on `HashMap`/`HashSet` iteration order, thread completion order,
  system time, or addresses.
- Noise instance order, structure placement order, and decoration pass order must be explicit and
  stable.
- Changing the generation algorithm or related data requires changing the generator
  descriptor/fingerprint. Existing saves keep their original descriptor and never silently change
  terrain.
- Performance work must not change f32 bit patterns, random consumption order, or output content.

**Why:** Determinism is the prerequisite for reproducible saves, reproducible bugs, and comparable
performance.

**Verification:** For a fixed seed set, generate a fixed chunk set and compare content digests
(SHA-256) bit-for-bit.

---

### Rule 10 · Critical facts need bounded, reliable paths

**Requirements**

- Accepted business facts (block changes, inventory commits, entity transfers, spawn/teleport, save
  acknowledgements) must have a unique terminal state, observable age, and an explicit
  failure/retry/close policy.
- Critical paths use explicit bounded queues plus receipts. ECS Events are not the sole carrier.
- ECS Events are suitable for tick-to-tick delivery, reconstructible facts, and observability.
  Capacity management must not drop critical facts.
- One operation has exactly one terminal state; duplicate requests must be idempotent.

**Why:** `Events<T>` can be cleared by capacity policy and has no receipt. "Sent" does not mean
"processed".

**Anti-pattern:** Using `world.send_event(BlockChanged { .. })` as the sole source of truth for
saves or networking.

**Correct:** `BlockChangedQueue` (bounded, capacity-queryable) plus `NetworkIntent` (ordered
admission, receipts).

---

### Rule 11 · Every queue, cache, and worker has limits

**Requirements**

- Every queue limits count, bytes, in-flight work, waiters, and oldest age simultaneously.
- Saturation returns an explicit result: `Busy` / `Rejected` / `Closed`, and the caller backs off
  or degrades.
- No unbounded `spawn`, unbounded `Vec` growth, or unbounded caches. Oversized single objects need a
  dedicated policy (reject/stream/isolate).
- Every accepted task must eventually reach `success / failure / cancelled / worker-fault / closed`.
- Shutdown must drain or terminate under an explicit failure policy; "the process exits" is not
  cleanup.

**Why:** Unbounded is the root of latency explosions and OOM. Silent dropping makes state and
clients disagree.

**Anti-pattern**

```rust
// ❌ Spawn one task per request, even when the queue is full
for request in requests {
    tokio::spawn(handle(request));
}
```

**Correct**

```rust
// ✅ Return admission failure immediately and let the caller back off
match executor.try_submit(job) {
    Ok(ticket) => pending.push(ticket),
    Err(SubmitError::Busy) => return Err(Busy),
    Err(SubmitError::Closed) => return Err(Closed),
}
```

---

### Rule 12 · Plugins respect ownership and lifecycle

**Requirements**

- Rust plugins register systems/resources through `Plugin`; dynamic plugins attach through the
  `SCPlugin` lifecycle.
- Region-facing APIs exposed to plugins must be **owner-scoped**. Plugins must not bypass owners to
  write the world, and must not hold ECS/chunk guards across `await`.
- Unload order: reject new callbacks -> unregister systems -> cancel/drain tasks -> wait for
  callbacks to exit -> release the dynamic library.
- C-ABI table changes require a version bump or capability negotiation. Do not add/remove function
  pointers while claiming the same version.
- Changing a cross-DLL visible resource layout (including adding fields) requires rebuilding every
  Rust plugin.

**Why:** A dynamic library unloaded while its function pointers are still running is a segfault.
A plugin bypassing its owner makes rule 1 meaningless.

**Anti-pattern:** A plugin's `disable` only sets `enabled = false` while background tasks keep
writing blocks.

**Correct:** `disable` stops admission, unregisters systems, drains queues, and returns only after
no callbacks are in flight.

---

## 3. Crate Map and Dependency Direction

```
sc_bootstrap          process entry, plugin assembly, startup order
 ├── sc_ecs           World / App / Schedule / SystemParam / Region / macros
 ├── sc_network       Bedrock protocol, connections, chunk delivery, intent -> packet
 │    ├── sc_raknet
 │    ├── sc_binary   BinaryIo / ByteReader / ByteWriter
 │    ├── sc_nbt      NBT (Java / Bedrock / network)
 │    └── sc_packloader  version/behavior packs, JSON schema, component registry
 ├── sc_game          gameplay, region runtime, interaction, transfer, containers
 │    ├── sc_block    block mechanics, dense snapshots, change queue
 │    ├── sc_item     items, stacks, inventories
 │    ├── sc_entity   entity spawning and management
 │    ├── sc_command  command registration/dispatch
 │    └── sc_world    chunks/columns, LevelDB, generator interface, writeback
 │         └── sc_worldgen  three-layer generation + noise kernel
 ├── sc_plugin        dynamic plugin loading/lifecycle
 └── sc_plugin_api    C-ABI Host API
```

**Dependency discipline**

- Dependencies point downward only: `sc_network` does not know `sc_game` gameplay types; `sc_game`
  does not know packet structs.
- `sc_block` must not depend on `sc_network`; block definitions are not bound to a protocol.
- Shared types belong in protocol-independent boundary crates/modules. Do not stuff packet types
  into `sc_utils` for convenience.

---

## 4. Scheduling and Region Ownership

### 4.1 Schedule labels

| Label | Owner | What goes here |
|---|---|---|
| `PreStartup` -> `SCPreStartup` -> `SCStartup` -> `SCPreLoad` -> `SCLoad` -> `SCPostLoad` -> `PostStartup` | Startup | Logging, config, version packs, registries, world mounting |
| `Update` | **Root control plane** | Hub tick, transfer routing, announcements, reconcile, lifecycle |
| `SCMovementInput` | Input | Player input consumption, visibility sync, region ownership sync |
| `SCGameTick` | **Gameplay tick** | Entities, item drops, block ticks, fluids, hunger, portals, dimension transactions |
| `SCMovementBroadcast` | Broadcast | Deduplicated movement broadcast, entity visibility |
| `SCChunkReorder` / `SCChunkSend` | Chunks | Per-player reorder, budgeted send |
| `SCPluginConnectionUpdate` / `SCConnectionUpdate` | Connection | Connection-level plugin and kernel logic |
| `SCPluginEventUpdate` / `SCEventUpdate` | Events | Plugin business events, kernel event consumption |
| `PostUpdate` / `Last` | Teardown | Dirty flags, exit cleanup, flushing |

**Hard rule:** do not register gameplay systems in the root `Update`. It is the server-wide control
plane, not a global write point for game state.

### 4.2 System example

```rust
use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;
use sc_ecs::entity::EntityId;
use sc_ecs::event::Event;
use sc_ecs::params::event::EventReader;
use sc_ecs::params::resource::ResMut;
use sc_ecs::resource::Resource;
use sc_utils::schedule::SCGameTick;

#[derive(Event, Clone, Copy, Debug)]
pub struct BlockTickDue {
    pub entity: EntityId,
    pub position: sc_block::position::BlockPosition,
}

/// Per-tick block-tick budget: bounded processing; the rest waits for the next tick.
#[derive(Resource, Default)]
pub struct BlockTickBudget {
    pub remaining: u32,
}

fn consume_block_ticks(mut budget: ResMut<BlockTickBudget>, mut due: EventReader<BlockTickDue>) {
    for tick in due.read() {
        if budget.remaining == 0 {
            // Bounded: leave the rest for the next tick instead of growing without limit.
            break;
        }
        budget.remaining -= 1;
        // Decide and enqueue (the concrete state comes from gameplay rules):
        // queue.push(BlockChange { .. });
        log::trace!("block tick at {:?}", tick.position);
    }
}

pub struct BlockTickPlugin;

impl Plugin for BlockTickPlugin {
    fn build(&self, app: &App) {
        app.insert_resource(BlockTickBudget { remaining: 256 })
            .add_event::<BlockTickDue>()
            .add_systems(SCGameTick, consume_block_ticks);
    }
}
```

### 4.3 Region parallelism

- `BoundedRegionScheduler<RegionId>` is a **bounded** worker pool; the same Region is not
  re-entrant.
- `EntityRegion<RegionId>` says which region ticks an entity. Cross-region moves hand over
  ownership, not the entity itself.
- `RegionHub` is split into per-region mailboxes to avoid a whole-map write lock.
- The root runner may still execute `SCGameTick` single-threaded today. **Do not** claim "region
  parallelism has taken over all gameplay" just because a region scheduler exists in the code.

---

## 5. ECS Handbook

### 5.1 Parameter cheat sheet

| Parameter | Meaning | Notes |
|---|---|---|
| `Res<T>` | Read-only resource guard | May be held across `await`, but blocks writers; keep it short |
| `ResMut<T>` | Exclusive write guard | Do not hold together with `Res<T>` for the same resource |
| `Query<T>` | Iterate entities that have component `T` | **Order is unspecified**; never depend on it |
| `Components<T>` | Random access to a component by entity | Prefer an index when not scanning |
| `EventReader<E>` | Read events since this system last ran | Do not `send_event::<E>` in the same system |
| `Local<T>` | System-private state | Cursors, caches, counters |
| `World` | Full world handle | Always injectable; do not use it to bypass owners and write state |

### 5.2 Components, resources, events

```rust
use sc_ecs::component::Component;
use sc_ecs::event::Event;
use sc_ecs::resource::Resource;

/// An entity's glow aura (pure data, no behavior).
#[derive(Component, Clone, Copy, Debug)]
pub struct GlowAura {
    pub radius: u8,
}

/// A global pulse budget (singleton).
#[derive(Resource, Default)]
pub struct GlowBudget {
    pub remaining: u32,
}

/// A one-shot pulse request (observable and droppable).
#[derive(Event, Clone, Copy, Debug)]
pub struct GlowPulse {
    pub entity: sc_ecs::entity::EntityId,
}
```

**Composition first:** do not build a `trait BlockBehavior` class tree. A chest is
`BlockEntityRef + BlockInventory + BlockCustomName`; a furnace is
`BlockEntityRef + BlockInventory + BlockProcessState`. New behavior = new components + new systems.

### 5.3 Lock discipline

- Release `Res`/`ResMut`, component guards, chunk guards, and cache guards before `await`; take an
  owned snapshot first.
- Do not hold `Res<T>` and `ResMut<T>` for the same resource simultaneously.
- Do not recurse into another locking handler while holding a column lock.
- `Arc<C>` solves lifetime, not ownership. Locks inside components do not replace owner validation.

### 5.4 Event semantics

- Events are **observability/triggers**, not durable facts. Capacity management may clear old
  buffers.
- Reading `Events<E>` and calling `send_event::<E>` in the same system deadlocks. Send a different
  event type, or collect first and send after the system finishes.
- Use explicit queues for reliability (rule 10).

### 5.5 Async systems

```rust
use sc_ecs::async_manager::async_system;

/// Use only when blocking is genuinely required; the mode must be written explicitly.
#[async_system("block_on")]
async fn flush_metrics(world: sc_ecs::world::World) {
    // Do not hold any ECS guard across an await.
}
```

- `async_system` supports `"block_on"` only. Do not try to make it spawn a future that holds
  guards.
- Genuinely parallel heavy work belongs in a bounded worker (such as `WorldChunkExecutor`), not a
  bare `spawn` inside a system.

---

## 6. Data-Driven Pipeline

### 6.1 Stages

```
version-pack files
  -> sc_packloader: sorted discovery, bounded reads, schema parsing, path-qualified diagnostics
  -> sc_block / sc_item / plugins: semantic validation, reference resolution, compilation
  -> private builder: publish once, only after everything passes
  -> Arc<immutable snapshot>: registries + dense columns + default states + fingerprint
  -> systems: read-only snapshot, O(1) indexing
```

**Failure semantics:** any stage failure **publishes no partial result**, does not fall back to old
data, and does not fill in defaults. Errors must include pack identity, file path, field path, and
conflicting path.

### 6.2 Block JSON contract

```json
{
  "format_version": "1.10.0",
  "minecraft:block": {
    "description": {
      "identifier": "example:glow_crystal",
      "states": { "example:lit": [false, true] }
    },
    "components": {
      "minecraft:collision_box": { "origin": [-8, 0, -8], "size": [16, 16, 16] },
      "minecraft:destructible_by_mining": { "value": 1.5 },
      "minecraft:loot": "loot_tables/blocks/glow_crystal.json",
      "sc:glow_aura": { "radius": 8 }
    },
    "permutations": [
      {
        "condition": "q.block_property('example:glow_crystal','example:lit') == true",
        "components": { "minecraft:light_emission": 12 }
      }
    ],
    "sc:protocol_runtime_ids": [8123, 8124]
  }
}
```

Must-follow rules:

- Path = `definitions/blocks/<namespace>/<path>.block.json`, and it must equal the identifier.
- The state set is the Cartesian product of `description.states`
  (`description.default_states` is a compatibility alias). A property-less block has one empty
  state.
- The default state is the **first declared value** of each property (canonical index 0). There is
  no separate default-state field.
- Canonical order: property names ascending -> declared value order -> row-major, rightmost
  fastest.
- `sc:protocol_runtime_ids` corresponds item by item to canonical order and comes from the
  extraction source. **Never recompute it by sorting.**
- `minecraft:loot` accepts a string path or a `{ "table": "..." }` object.
- `minecraft:air` must exist and be a single empty state.
- Unknown fields, duplicate keys, incomplete Cartesian products, and length mismatches are explicit
  errors.

### 6.3 Read-only queries

```rust
use sc_block::block_json::BlockJsonRegistry;
use sc_block::registry::BlockStateRegistry;
use sc_world::chunk::BlockRuntimeId;

/// Runtime id -> dense state index -> static capability column.
fn light_emission(
    world: &sc_ecs::world::World,
    runtime_id: BlockRuntimeId,
) -> Option<u8> {
    let snapshot = world.get_resource::<BlockJsonRegistry>()?.get()?;
    let state = world
        .get_resource::<BlockStateRegistry>()?
        .by_runtime_id(runtime_id)?;
    snapshot.light_emission_of(state.0)
}
```

**Forbidden on hot paths:** `serde_json::from_value`, component lookup by name, iterating all
states, cloning the whole snapshot.

### 6.4 Identity and fingerprints

| Identity | Purpose |
|---|---|
| identifier | Declared identity of a block/item type |
| `BlockTypeId` | Dense type index in the current registry |
| `BlockStateId` | Dense state index in the current registry |
| state hash | Save/protocol hashed identity (canonical FNV1a-32) |
| `protocol_runtime_id` | Palette order id for a specific profile |
| content fingerprint | Input identity for generators/caches/saves |

`BlockStateId` is stable only for the lifetime of the current snapshot. **Never write it to a save**
and never treat it as a permanent plugin id.

---

## 7. Macros and Extension Points

### 7.1 Derive macros

| Macro | Purpose | Example |
|---|---|---|
| `Resource` | Singleton resource; id derived from type layout | `#[derive(Resource, Default)]` |
| `Component` | Entity component | `#[derive(Component, Clone)]` |
| `Event` | Event (also a Component) | `#[derive(Event, Clone)]` |
| `EnumEvents` | Enum event dispatch + bulk registration | `#[derive(EnumEvents)]` |
| `ScheduleLabel` | Custom schedule label | `#[derive(ScheduleLabel, Clone, Debug, Hash, PartialEq, Eq)]` |
| `BinaryIo` | Generate reads/writes in field order | `#[derive(BinaryIo)]` |
| `MinecraftPacket` | Register packet id/direction | `#[derive(MinecraftPacket)]` |
| `SCPlugin` | Dynamic plugin boilerplate | `#[derive(SCPlugin)]` |
| `ScError` | Error type with a code | `#[derive(ScError)]` |

**Warning:** a `Resource` id comes from **type layout** (repr + name + alphabetically sorted field
types). Adding a field to a cross-DLL visible resource changes the id, and old plugins will not
find it. Rebuild the plugins.

### 7.2 Declarative macros: the single source of truth

`define_block_columns!` generates the entire `BlockJsonSnapshot` (fields, construction, `push_row`,
length assertions, column decoding). Adding a component costs one line; a missing declaration fails
at `assert_all_components_compiled!`.

```rust
define_block_columns! {
    simple {
        light_emission: Option<u8> = LightEmission => |l: LightEmission| Some(l.0),
        glow_aura: Option<u8> = GlowAura => |g: GlowAura| Some(g.radius),
    }
    presence {
        unbreakable: bool = Unbreakable,
    }
    contextual {
        collision: Option<Vec<[f32; 6]>> = CollisionBoxes => compile_collision,
    }
    derived {
        liquid: Option<Box<str>>,
        drops: Option<DropCompiled>,
    }
}
```

Other common macros:

- `components_export![...]`: component registry + X-macro export for downstream exhaustiveness
  checks.
- `types_export!`: behavior-pack JSON type container + dispatch enum.
- `all_tuples!`: implement traits for tuples (plugin groups, system parameters).
- `declare_log_bridge!`: forward `log` from a dynamic plugin to the host.

**Test:** if one list must be manually synchronized in two places, replace it with a macro or a
compile-time assertion.

### 7.3 Two kinds of plugins

**In-process Rust plugin**

```rust
use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;

pub struct MyFeaturePlugin;

impl Plugin for MyFeaturePlugin {
    fn build(&self, app: &App) {
        app.insert_resource(MyState::default())
            .add_event::<MyEvent>()
            .add_systems(sc_utils::schedule::SCGameTick, my_system);
    }
}
```

**Dynamic library plugin (inside a version pack)**

```rust
use sc_ecs::app::App;
use sc_plugin::SCPlugin;

sc_plugin::declare_log_bridge!();

#[derive(SCPlugin)]
pub struct MyDynamicPlugin;

impl SCPlugin for MyDynamicPlugin {
    fn new() -> Self { Self }

    fn enable(&self, app: &App) {
        app.add_systems(sc_utils::schedule::SCPluginEventUpdate, my_plugin_system);
    }

    fn disable(&self, _app: &App) {
        // Unregister this plugin's commands/data; stop admitting work and drain in-flight tasks
        // before returning. Do not just set enabled = false and let background tasks write the world.
    }
}

#[no_mangle]
#[allow(improper_ctypes_definitions)]
pub extern "C" fn get_plugin() -> Box<dyn SCPlugin> {
    Box::new(MyDynamicPlugin::new())
}
```

---

## 8. Network, Protocol, and Intents

### 8.1 Data flow

```
RakNet inbound
 -> decrypt/decompress/framing
 -> profile decode -> protocol DTO
 -> boundary adapter -> protocol-independent game request -> owner
 -> authoritative commit + receipt -> NetworkIntent
 -> intent hook -> recipient routing -> encoding
 -> packet hook -> ConnectionGate (identity/budget/ordered admission) -> RakNet
```

### 8.2 Packet definition

```rust
use sc_binary::interfaces::{Reader, Writer};
use sc_binary::BinaryIo;
use sc_network_macros::MinecraftPacket;

/// Example: a clientbound counter packet (field order is wire order).
#[derive(Clone, Debug, BinaryIo, MinecraftPacket)]
pub struct ExampleCounter {
    pub counter: u32,
}
```

> The `MinecraftPacket` derive dispatches through a **same-named variant** in `MinecraftPackets`.
> A new packet must also add `ExampleCounter(ExampleCounter)` to that enum and assign a protocol id,
> or the derive will not compile. Do not derive it for internal-only structs.

**Rules:**

- Field order, varints, presence, bit fields, and enum discriminants must match the target
  profile's fixtures.
- Every packet needs at least one golden round-trip test; boundaries (truncation, invalid varint,
  unknown id) need defined behavior.
- Do not mark an unverified packet "supported", and do not pass off debug suppression as
  compatibility.

### 8.3 Send result semantics

| Result | Meaning |
|---|---|
| `Admitted` | Entered the connection's ordered chain; **does not mean the client received or loaded it** |
| `Cancelled` / `SuppressedByDebug` | Not sent; must not advance spawn/view state |
| `Busy` | Not accepted yet; caller backs off |
| `StaleContext` / `StaleSession` | Old context; clean up only your own resources |
| `Closed` / `Failed` | Ends under the connection failure policy |

---

## 9. Persistence and Compatibility

- One owner per LevelDB instance. Writes go through a bounded `WritebackQueue`, and
  `SaveAck(key, generation)` clears dirty state.
- An old snapshot must not overwrite a newer version; an old ACK must not clear dirty state
  produced later.
- Chunk unload: finish the dirty snapshot and SaveAck before despawning block entities.
- Preserve unknown NBT verbatim; do not discard it because "we don't use it".
- Do not add LevelDB keys/columns without a migration story; do not change palette encoding without
  fixtures.
- Reopening a world must mint a new `WorldInstanceId`; old tasks/receipts are rejected by identity.

---

## 10. Performance Working Rules

1. **Measure before optimizing.** An "optimization" without a profile is a refactor.
2. **Fix the benchmark:** seed, protocol version, version-pack fingerprint, save, hardware, build
   profile (release), thread count, sample size.
3. **Prove output consistency:** a performance PR must show bit-identical output (chunk digests,
   encoded bytes).
4. **Do not change semantics:** f32 bit patterns, random consumption order, structure/decoration
   order, and event order must not be "cleaned up" along the way.
5. **Report separately:** single-core and multi-core; CPS/TPS, p50/p95/p99, RSS, allocation rate,
   queue age.
6. **Do not claim unmeasured wins.** Do not write "30% faster" without comparison data; do not
   present estimates as guarantees.

---

## 11. Verification Checklist

### 11.1 Commands

```bash
cargo check -p <crate> -j 1
cargo test -p <crate> --lib
cargo clippy -p <crate> --all-targets
cargo fmt --all -- --check
```

For performance changes, additionally:

```bash
cargo build --release -p <bench-target>
# Fixed seeds / fixed chunk set; compare before/after digests
```

### 11.2 Minimum verification by change type

| Change | Must verify |
|---|---|
| New component/column | Parse success/failure cases; undeclared = `None`; real pack compiles |
| New system | Correct schedule; bounded; no guards across `await`; unit tests cover decisions |
| New packet | Golden byte round-trip; boundary errors; existing packets unaffected |
| Generation algorithm | Fixed-seed digests identical or an explicit version bump; old-save policy |
| Save format | Round-trip fixtures; old data readable; unknown NBT preserved |
| Performance | Output consistency + before/after data on fixed hardware |
| Plugin ABI | Version negotiation; unload drains; old plugin behavior |

### 11.3 Things you must not claim

- Without a real client, do not say "the protocol is supported".
- Without crash-recovery testing, do not say "data cannot be lost".
- Without stress testing, do not say "stable under high concurrency".
- Without a fixed-environment comparison, do not say "performance improved".

---

## 12. Agent Workflow

### 12.1 Standard steps

1. **Read:** locate the relevant crates/modules/call sites; read existing tests and error handling;
   confirm where data comes from and where it goes.
2. **Draw boundaries:** which owner does this change belong to? Does it cross Regions? Does it touch
   protocol/save/ABI?
3. **Plan:** list the files to change and how to verify them. Get user confirmation for large
   changes.
4. **Change in small steps:** one logical unit at a time; do not refactor unrelated code; do not
   reorder formatting.
5. **Verify:** `cargo check -p ... -j 1` -> targeted tests -> release benchmarks when necessary.
6. **Report:** what changed, why, verification results, risks, unfinished items.

### 12.2 Prohibitions

- `git reset --hard` / `checkout -- .` / `clean -fd` / deleting user files.
- `#[allow(...)]` to hide a real problem just to compile (unless a comment explains why).
- `unwrap()` in hot paths to "get it running first".
- Inventing APIs, field names, protocol ids, or configuration keys.
- Rewriting a module "from experience" without reading the code.
- Committing runtime data (worlds, logs, `.scver`, `target/`).
- **Submitting unreviewed generated code ("pure vibe coding").**

### 12.3 Report template

```markdown
## What changed
- Files/modules: ...
- Behavior changes: ...

## Why
(Problem, constraints, trade-offs)

## Verification
- cargo check -p ... -j 1: passed
- cargo test -p ... --lib: xx passed
- New tests: ...

## Risks / unfinished
- Save/protocol/ABI impact: ...
- Open questions: ...
```

---

## 13. Anti-Pattern Quick Reference

| Anti-pattern | Why it is wrong | Do instead |
|---|---|---|
| `column.set_block` inside a system | Bypasses owner/version/facts | `BlockChangeQueue` |
| `world.insert_chunk` inside a worker | No identity; may overwrite newer state | Identity-carrying result + owner publish |
| Global `Mutex<Vec<Change>>` applied by one thread | Parallelism drops to one | Region-local queues |
| `use sc_network::...Packet` in the game domain | Binds gameplay to protocol | `NetworkIntent` |
| `if name == "minecraft:water"` | Hard-coded block | Snapshot capability columns |
| `HashMap` iteration deciding generation order | Non-deterministic | Sort or use an explicit sequence |
| Unbounded `tokio::spawn` | OOM / latency explosion | Bounded executor + Busy |
| Events as a reliable queue | Can be cleared; no receipt | Explicit bounded queue + terminal state |
| Adding fields to a cross-DLL resource without rebuilding plugins | Resource id changes | Rebuild all plugins |
| Changing generation without changing the fingerprint | Existing saves silently change | New descriptor/version |
| `unwrap()` on external data | Crash | `Result` + path-qualified error |
| `println!` for debugging | Pollutes output; no levels | `log` + `t_log!` |

---

## 14. Glossary

| Term | Meaning |
|---|---|
| **Region** | An independently schedulable ownership unit; holds exclusive write permission for some chunks/shards |
| **owner** | The single authoritative mutator of an object at a given time |
| **epoch** | Ownership fencing token; increments on owner change, so old tasks are rejected |
| **incarnation** | Identity of one load instance for a key (changes on reload) |
| **generation** | Version of the content within one instance (increments on each commit) |
| **dense column** | A `Vec<T>` addressed by `BlockStateId`; O(1) on hot paths |
| **snapshot** | Load-time compiled, runtime-immutable `Arc` data |
| **fail-closed** | Reject invalid data/operations instead of degrading |
| **golden** | Fixed input/output bytes or data used for regression comparison |
| **intent** | Protocol-independent game -> network output description |
| **spillover** | Cross-chunk structure/decoration results that must be delivered and applied reliably |
| **descriptor** | Generator identity: algorithm version + data fingerprint + configuration |

---

## 15. AI-Assisted Contributions

### 15.1 Position

Generative AI is **allowed and encouraged**. This project is built with AI collaborators in the
loop, and using LLMs, coding agents, or completion tools is not a quality signal by itself. The
quality signal is whether the submitted change is understood, correct, compatible, and tested.

This section applies equally to humans using AI and to AI agents working directly in the repository.

### 15.2 The required loop

Before submitting anything, complete this loop:

1. **Read the owning module and its callers.** Do not generate against an imagined API.
2. **Verify every symbol.** Types, fields, config keys, packet ids, NBT keys, and macros must exist.
   The compiler is the authority, not the model.
3. **Respect the architecture.** Rules 1–12, the data-driven pipeline, ECS composition, macros as
   the single source of truth, Region ownership, and bounded queues are mandatory.
4. **Compile and test.** Run `cargo check` and targeted tests. Report the actual commands and
   results.
5. **Review the complete diff as if someone else wrote it.** Remove generated noise, dead code,
   speculative abstractions, and comments that restate the code.
6. **Disclose substantial assistance** in the pull request (tool and scope), so reviewers have
   context.

### 15.3 Prohibited

- **Pure vibe coding:** submitting generated output without reading, compiling, testing, or
  architectural review.
- Inventing protocol layouts, persistence formats, NBT keys, or configuration fields.
- Deleting or weakening tests, swallowing errors, or bypassing owner checks to make generated code
  "pass".
- Mass-generating pull requests or issues that shift review burden onto maintainers.
- Claiming verification that was not performed, or presenting model output as evidence.
- Pasting secrets, tokens, player data, or private logs into external tools.

### 15.4 If you are an AI agent

Follow this file literally. "The user asked for it" does not override rules 0–12. If a request
conflicts with the charter, surface the conflict and propose a compliant alternative instead of
silently violating the architecture. When you are unsure whether an API exists, read the code; do
not invent it.

### 15.5 Maintainer rights

Maintainers may close low-effort generated pull requests without a detailed review, request an
explanation of any part of the change, and require disclosure of substantial AI assistance. These
actions are about protecting review quality and architectural integrity, not about policing tools.

---

**Final rule:** if you are unsure whether a change violates the charter, **stop and ask** rather
than writing first and explaining later. This project is already complex enough; the only thing that
keeps it manageable is everyone's restraint around boundaries.

**Contact:** maintainer email **<youzikua@gmail.com>**; development QQ group **1138993589**.
