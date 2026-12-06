<!-- omit in toc -->
<div align="center">
  <h1>🤝 Contributing to SculkBedrock</h1>
  <p><strong>Thank you for taking the time to contribute! ❤️</strong></p>

  [![English](https://img.shields.io/badge/English-2769da?style=for-the-badge)](CONTRIBUTING.md)
  [![简体中文](https://img.shields.io/badge/简体中文-1e293b?style=for-the-badge)](CONTRIBUTING_zh_CN.md)

  <p>
    <a href="CODE_OF_CONDUCT.md">
      <img src="https://img.shields.io/badge/Code_of_Conduct-Contributor_Covenant_2.1-2769da?style=flat-square" alt="Code of Conduct">
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/github/license/sculkbedrock/sculkbedrock?style=flat-square" alt="License">
    </a>
    <a href="AGENTS.md">
      <img src="https://img.shields.io/badge/Architecture-AGENTS.md-1e293b?style=flat-square" alt="Architecture Charter">
    </a>
  </p>
</div>

All types of contributions are encouraged and valued. See the [Table of Contents](#table-of-contents) for different ways to help and details about how this project handles them. Please make sure to read the relevant section before making your contribution — it makes review much smoother for everyone involved. 🎉

> [!TIP]
> **Other ways to support SculkBedrock**
>
> - ⭐ Star the repository
> - 📣 Share it with other Bedrock server developers
> - 🔗 Reference this project in your own project's README
> - 💬 Mention the project at local meetups and tell your friends or colleagues

### 📬 Contact & Community

| Channel | Details |
| :--- | :--- |
| **Maintainer Email** | **<youzikua@gmail.com>** |
| **Development QQ Group** | **1138993589** |

<!-- omit in toc -->
## Table of Contents

- [Code of Conduct](#code-of-conduct)
- [I Have a Question](#i-have-a-question)
- [I Want To Contribute](#i-want-to-contribute)
  - [Legal Notice](#legal-notice)
  - [Reporting Bugs](#reporting-bugs)
  - [Suggesting Enhancements](#suggesting-enhancements)
  - [Your First Code Contribution](#your-first-code-contribution)
  - [Improving The Documentation](#improving-the-documentation)
  - [Generative AI Policy](#generative-ai-policy)
- [Styleguides](#styleguides)
  - [Commit Messages](#commit-messages)
  - [Pull Requests](#pull-requests)
- [Join The Project Team](#join-the-project-team)
- [FAQ](#faq)
- [Attribution](#attribution)

---

## Code of Conduct

This project and everyone participating in it are governed by the
[SculkBedrock Code of Conduct](CODE_OF_CONDUCT.md). By participating, you are expected to uphold
this code. Please report unacceptable behavior to **<youzikua@gmail.com>**.

---

## I Have a Question

> If you want to ask a question, we assume you have first read the [README](README.md) and searched
> the existing issues.

Before you ask a question, it is best to search for existing issues that might already answer it. If
you find a suitable issue and still need clarification, you can write your question there. Searching
the internet first is also advisable.

If you still need to ask a question, we recommend the following:

- Open an issue with a clear title and as much context as you can provide.
- Or ask in the development QQ group: **1138993589**.
- Or email the maintainer: **<youzikua@gmail.com>** (use email for anything sensitive).
- Include your version-pack identity, protocol version, build type (debug/release), OS, and what you
  have already tried.

Questions that are really bug reports or feature requests should use the corresponding sections
below, so they can be tracked properly.

---

## I Want To Contribute

### Legal Notice

> When contributing to this project, you must agree that you have authored 100% of the content, that
> you have the necessary rights to the content, and that the content you contribute may be provided
> under the project license.
>
> The project is released under **LGPL-3.0** by default; see [`LICENSE`](LICENSE). Code, data, and
> documentation you submit are distributed under the same license. If you reference third-party code
> or data, state the source and license in the pull request and confirm compatibility with
> LGPL-3.0.
>
> **Do not** submit content copied from commercial software, closed-source servers, or
> decompilation output. The project relies only on public documentation, public data formats, and
> open-source implementations.

### Reporting Bugs

<!-- omit in toc -->
#### Before Submitting a Bug Report

A good bug report should not leave others needing to chase you for more information. Please
investigate carefully, collect information, and describe the issue in detail. Complete the following
steps in advance to help fix the bug as fast as possible:

- Make sure you are using the latest code and version pack.
- Determine whether it is really a bug and not an environment problem (incompatible version pack,
  protocol version, missing `level.dat`, and so on). Read the [README](README.md) and the relevant
  code/tests first.
- Search the issue tracker to see whether someone has already reported (and possibly solved) the
  same problem.
- Collect information about the bug:
  - Stack trace or backtrace.
  - OS, platform, and version (Windows, Linux, macOS; x86 or ARM).
  - Rust toolchain version, build type (debug/release), and CPU core count.
  - Exact commit hashes (or release tags) for SculkBedrock, the version pack (`VersionPacks`), and any plugins in use.
  - Version-pack identity and protocol version (for example `Vanilla-1.26.40` / `bedrock:2168`).
  - Input and output, if relevant.
  - Whether you can reproduce it reliably, and whether older versions behave differently.
  - For performance issues: CPS/TPS, view distance, player count, and thread count.

<!-- omit in toc -->
#### How Do I Submit a Good Bug Report?

> **Never** report security-related issues, vulnerabilities, or bugs containing sensitive
> information in the public issue tracker. Send them by email to **<youzikua@gmail.com>** instead.

We use GitHub issues to track bugs and errors. If you run into a problem:

- Open an issue. Since it is not yet certain whether it is a bug, do not label it as one
  prematurely.
- Explain the behavior you expected and the behavior you actually observed.
- Provide as much context as possible and describe the **reproduction steps** someone else can
  follow. This usually includes a minimal reproduction, relevant configuration, and the exact
  version pack.
- Include the information collected in the previous section.
- Redact tokens, keys, IP addresses, and player-private data from logs before posting.

Once filed:

- The project team will triage and label the issue.
- A team member will try to reproduce it with your steps. If there are no reproduction steps or no
  obvious way to reproduce it, the team will ask for them and mark the issue as needing a
  reproduction. Bugs without a reproduction will not be addressed.
- If the team can reproduce it, the issue will be marked for fixing (`Status: Confirmed`) and may receive additional labels (for example `Priority: Critical`).
- Fixes are welcome; see [Your First Code Contribution](#your-first-code-contribution).

<!-- omit in toc -->
#### Reporting Security Issues

**Do not** disclose exploitable vulnerabilities (authentication bypass, privilege escalation, remote
crashes, item duplication) in a public issue. Use the private channel:

- Email **<youzikua@gmail.com>**, or
- A GitHub private security report / Security Advisory in the repository.

Include the impact, affected versions/protocols, and reproduction conditions. The maintainer will
respect reporter privacy and coordinate disclosure.

### Suggesting Enhancements

This section guides you through submitting an enhancement suggestion, **including completely new
features and minor improvements to existing functionality**. Following these guidelines helps
maintainers and the community understand your suggestion and find related ones.

<!-- omit in toc -->
#### Before Submitting an Enhancement

- Make sure you are using the latest code and version pack.
- Read the [README](README.md) and the relevant code to see whether the functionality already exists
  or is intentionally out of scope.
- Search the issue tracker to see whether the enhancement has already been suggested. If it has, add
  a comment to the existing issue instead of opening a new one.
- Decide whether the idea fits the scope and aims of the project. This is a data-driven, ECS-based
  server; features that fight the architecture (hard-coded block/item behavior, global single-thread
  mutation, unbounded queues, protocol logic in the game domain) will not be accepted.
- Keep in mind that we want features useful to most users, not just a small subset. If you are
  targeting a minority use case, consider an add-on/plugin instead.

<!-- omit in toc -->
#### How Do I Submit a Good Enhancement Suggestion?

Enhancement suggestions are tracked as GitHub issues.

- Use a **clear and descriptive title**.
- Provide a **step-by-step description** of the suggested enhancement in as much detail as possible.
- **Describe the current behavior** and **explain which behavior you expected instead**, and why.
  Mention alternatives that do not work for you.
- Explain how the change fits the existing architecture: which data drives it, which systems consume
  it, which owner publishes it, and what its bounds are.
- **Explain why this enhancement would be useful** to most users. Pointing to other projects that
  solved it better is welcome as inspiration, not as a substitute for design.
- Include screenshots or recordings for UI/visual changes.

> [!NOTE]
> Please use the forms in [`.github/ISSUE_TEMPLATE/`](.github/ISSUE_TEMPLATE/) when filing an issue. Maintainers triage new issues with `Status: *`, `Type: *`, `Priority: *`, `Area: *`, and `OS: *` labels (plus `Good First Issue` / `Help Wanted` for community tasks).

### Your First Code Contribution

In this section:

- [Before You Start](#before-you-start)
- [Environment and Build](#environment-and-build)
- [Repository Map](#repository-map)
- [Three Design Axioms](#three-design-axioms)
- [Common Recipes](#common-recipes)
- [Code Style](#code-style)
- [Concurrency and Ownership Red Lines](#concurrency-and-ownership-red-lines)
- [Testing Requirements](#testing-requirements)
- [Version Packs and Lockstep Rebuilds](#version-packs-and-lockstep-rebuilds)

#### Before You Start

- For bugs, crashes, and protocol incompatibilities, search existing issues first.
- For new features, open an issue describing the **motivation, boundaries, and relationship to the
  existing architecture** before writing code.
- Large changes (cross-crate refactors, protocol layout changes, save-format changes, scheduling
  model changes) must be **designed before they are implemented**. Pull requests that skip this step
  are likely to be split or closed.
- Read [`AGENTS.md`](AGENTS.md). It is the architectural charter (and the working agreement for AI
  collaborators); every pull request must satisfy it.

Good first contributions:

- Add unit tests and golden fixtures, especially for parsing, encoding, and deterministic paths.
- Improve error messages: replace "silent fallback/default" with **explicit, path-qualified
  failure**.
- Replace hard-coded block/item names with reads from the compiled snapshot.
- Small documentation, example version-pack, and debug-command improvements.

Changes this project does **not** accept:

- Weakening assertions, deleting failing tests, or swallowing errors into defaults just to make the
  build green.
- Claiming a performance win without measurement, or silently rearranging hot paths.
- "Drive-by refactors" that break save compatibility (LevelDB keys, NBT layout, palette/hash rules).
- Pulling in a heavy dependency for something a few dozen lines can solve (discuss it in an issue
  first).
- Unreviewed AI-generated output ("pure vibe coding") or generated code that ignores the project's
  architecture — see [Generative AI Policy](#generative-ai-policy).

#### Environment and Build

**Toolchain**

- Rust stable (edition 2021). Install from <https://www.rust-lang.org/tools/install>.
- `rustfmt` and `clippy` components are recommended.
- The workspace pins `resolver = "1"` **deliberately**: bumping it re-resolves features and the
  dependency graph, and needs a separate review.

**Runtime prerequisites**

1. **Version pack (required).** The server cannot start without one. Put a `.scver` file in
   `version_packs/`.
2. **World data.** Prepare at least one world directory containing `level.dat`
   (for example `worlds/OverWorld/level.dat`).
3. **Configuration.** Ports, MOTD, view distance, per-tick chunk budget, and spawn threshold live in
   `server_properties.toml`.

**Common commands**

```bash
# Type check (fastest daily feedback; use -j 1 on low-memory machines)
cargo check -p sc_bootstrap -j 1

# Check only the crate you changed
cargo check -p sc_block -j 1
cargo check -p sc_packloader -j 1

# Targeted unit tests (preferred; do not run the whole workspace every time)
cargo test -p sc_block --lib
cargo test -p sc_packloader --lib
cargo test -p sc_game --lib

# Run the server
cargo run -p sc_bootstrap

# Release build (required to re-measure performance changes)
cargo build --release -p sc_bootstrap
```

> **Verification discipline:** the default is **incremental check + targeted unit tests**. Unless
> your change genuinely touches an end-to-end path, do not start the server and do not run the full
> integration suite. State exactly what you ran and what happened in the pull request.

**Formatting and lints**

```bash
cargo fmt --all
cargo clippy -p <crate-you-changed> --all-targets
```

Workspace lint configuration lives in the root `Cargo.toml` under `[workspace.lints]`.
`unsafe_code` and `missing_docs` are currently `allow`, but that is not permission to be careless:
every `unsafe` block needs a safety argument and a comment; public items should have doc comments.

#### Repository Map

```
crates/
  sc_ecs/            Async ECS: World / App / Schedule / SystemParam / Region
  sc_ecs_macros/     Resource / Component / Event / ScheduleLabel / async_system macros
  sc_binary/         Binary I/O and the BinaryIo derive (Bedrock wire foundation)
  sc_nbt/            NBT (Java / Bedrock / network dialects)
  sc_raknet/         RakNet transport
  sc_network/        Bedrock protocol, connection state, chunk delivery, intent -> packet
  sc_packloader/     Version/behavior pack loading, JSON schema, component registry, bundles
  sc_block/          Block mechanics: registry, dense snapshot columns, change queue, fluid/plant/workstation
  sc_item/           Items, stacks, player inventory
  sc_entity/         Entity spawning and management
  sc_world/          Chunks/columns, LevelDB storage, generator interface, writeback
  sc_worldgen/       Three-layer generation (Base / Structure / Decoration) and noise kernel
  sc_game/           Gameplay: block interaction, movement, transfer, containers, hunger, region runtime
  sc_command/        Command registration and dispatch
  sc_plugin/         Dynamic plugin loading and lifecycle
  sc_plugin_api/     C-ABI Host API (versioned function table)
  sc_bootstrap/      Process entry point, plugin assembly, startup order
  sc_vanilla/        Version-pack plugin sources (examples and vanilla implementations)
```

> Macro crates (`sc_ecs_macros`, `sc_binary_macros`, `sc_network_macros`,
> `sc_packloader_macros`, ...) live inside their parent crate's directory, for example
> `crates/sc_ecs/sc_ecs_macros`.

Dependency direction (simplified):

```
sc_bootstrap -> sc_game -> sc_world -> sc_worldgen
      |             |          |
      |             +-- sc_block / sc_item / sc_entity / sc_command
      |             +-- sc_network -> sc_raknet / sc_binary / sc_nbt
      +-- sc_packloader -> sc_block (compile-time data) / sc_item
```

**Hard constraints:**

- The game domain **must not** depend on concrete packet types. Protocol differences stay in
  `sc_network`.
- `sc_block` must not name concrete blocks (except the `minecraft:air` / `minecraft:unknown`
  sentinels). Behavior comes from version-pack data and plugins.
- `sc_network` must not directly mutate authoritative world state (blocks, inventories, chunks). It
  only produces/consumes intents.

#### Three Design Axioms

**1. Composition over inheritance**

Blocks are not ECS entities (map blocks use palette storage), but **block entities are pure ECS
entities**. Do not write `abstract class ChestBlockEntity`; a chest is a composition of components:

```rust
// Concept sketch: chest = identity + container + optional name + unknown-NBT stash + dirty flag.
// (BlockEntityKind / ItemStack are defined elsewhere; omitted here.)
use sc_ecs::component::Component;

#[derive(Component, Clone, Debug)]
pub struct BlockEntityRef {
    pub position: sc_block::position::BlockPosition,
    pub kind: BlockEntityKind,
}

#[derive(Component, Clone, Debug, Default)]
pub struct BlockInventory {
    pub slots: Vec<ItemStack>,
}

#[derive(Component, Clone, Debug, Default)]
pub struct BlockUnknownNbt {
    /// NBT written by clients or external tools that this code does not understand.
    /// Preserved verbatim and written back unchanged.
    pub raw: Vec<(String, sc_nbt::NbtValue)>,
}
```

Adding a new container should mean "a different set of components", not "a new subclass".

**2. Data-driven: JSON -> compile -> read-only snapshot -> dense columns**

Hot paths **do not read JSON, look up strings, or hit a HashMap**. The pipeline is fixed:

```
version-pack JSON
  -> sc_packloader: discovery, bounded reads, schema parsing, path-qualified diagnostics
  -> sc_block / sc_item: semantic validation and compilation
  -> Arc<immutable snapshot>: state tables + fixed dense columns addressed by BlockStateId
  -> systems: array indexing only
```

A block definition file (`definitions/blocks/<namespace>/<path>.block.json`):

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

Contracts you must remember:

- The state set is the **Cartesian product** of the value domains in `description.states`
  (`description.default_states` is a compatibility alias). The default state is the **first
  declared value** of each property (canonical index 0); there is no separate default-state field.
- Canonical state order: property names ascending -> values in declared order -> row-major, with the
  rightmost property changing fastest. `sc:protocol_runtime_ids` **corresponds item by item** to
  that order and is never derived by sorting.
- `minecraft:air` must exist and be a single empty state; missing air fails the whole pack.
- `minecraft:loot` accepts either a string path or a `{ "table": "..." }` object; do not invent a
  third form.
- Unknown fields, duplicate JSON keys, path/identifier mismatches, and wrong `protocol_runtime_ids`
  length are **always explicit errors**. Nothing may "look supported", and no default may be
  silently filled in.

Consumers read the snapshot only:

```rust
use sc_block::block_json::BlockJsonRegistry;
use sc_block::registry::BlockStateRegistry;
use sc_world::chunk::BlockRuntimeId;

/// Mining seconds for a runtime state; `None` when undeclared (the caller decides the explicit fallback).
fn mining_seconds(world: &sc_ecs::world::World, runtime_id: BlockRuntimeId) -> Option<f32> {
    let snapshot = world.get_resource::<BlockJsonRegistry>()?.get()?;
    let state = world
        .get_resource::<BlockStateRegistry>()?
        .by_runtime_id(runtime_id)?;
    snapshot.mining_seconds_of(state.0)
}
```

**3. Macros are the single source of truth, not syntactic sugar**

Whenever a list must be kept in sync in more than one place, generate it with a macro so that a
missing entry becomes a **compile error** instead of a silent runtime fallback. The canonical
example is the block snapshot's dense columns: adding a component costs one line in
`define_block_columns!`, and the field, capacity, row push, length assertions, and independent
column decoding are all generated. If you register a component in `sc_packloader` but forget to
declare its compilation strategy here, `assert_all_components_compiled!` fails the build.

```rust
// crates/sc_block/src/block_json/columns.rs (excerpt, real shape)
define_block_columns! {
    simple {
        light_emission: Option<u8> = LightEmission => |l: LightEmission| Some(l.0),
        // One new line -> the snapshot automatically gains one column.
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

The test: if you find yourself hand-writing two lists that "must stay in sync", replace them with a
macro or a `const` assertion.

#### Common Recipes

**Add a block component (end to end)**

Suppose you want `sc:glow_aura`, giving a block a glow radius.

*Step 1 — Define the component struct in `sc_packloader`*

`crates/sc_packloader/src/block/component.rs`:

```rust
use sc_ecs::component::Component;
use serde::Deserialize;

/// Glow aura radius (server-side gameplay data).
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct GlowAura {
    /// Radius in blocks.
    pub radius: u8,
}
```

*Step 2 — Register it in the component table*

Add one line to `components_export![...]` in `crates/sc_packloader/src/block/mod.rs`:

```rust
// Fragment: an entry inside components_export![...]
GlowAura = "sc:glow_aura",
```

*Step 3 — Declare the dense column in `sc_block`*

Inside `define_block_columns!` in `crates/sc_block/src/block_json/columns.rs`:

```rust
// Fragment: an entry inside the simple { ... } section of define_block_columns!
glow_aura: Option<u8> = GlowAura => |g: GlowAura| Some(g.radius),
```

*Step 4 — Add a read-only accessor*

`crates/sc_block/src/block_json/snapshot.rs`:

```rust
/// Glow aura radius (`sc:glow_aura`; `None` = undeclared).
pub fn glow_aura_of(&self, index: u32) -> Option<u8> {
    self.glow_aura.get(index as usize).copied().flatten()
}
```

*Step 5 — Consume it (read the snapshot, enqueue a change, never write the world directly)*

```rust
use sc_block::block_json::BlockJsonRegistry;
use sc_block::registry::BlockStateRegistry;
use sc_block::write::{update_flags, BlockChange, BlockChangeCause, BlockChangeQueue};
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::MinecraftWorldId;

/// A gameplay request to light up an aura (produced by a command, interaction, or scheduled tick).
pub struct GlowLitRequest {
    pub world_id: MinecraftWorldId,
    pub position: sc_block::position::BlockPosition,
    pub runtime_id: BlockRuntimeId,
    pub lit_state: BlockRuntimeId,
}

/// Called by a system each tick: only states that declare `sc:glow_aura` may light up.
fn request_glow_lit(
    world: &sc_ecs::world::World,
    queue: &mut BlockChangeQueue,
    request: GlowLitRequest,
) {
    let Some(snapshot) = world.get_resource::<BlockJsonRegistry>().and_then(|r| r.get()) else {
        return;
    };
    let Some(state) = world
        .get_resource::<BlockStateRegistry>()
        .and_then(|r| r.by_runtime_id(request.runtime_id))
    else {
        // Unregistered runtime id: give up explicitly; never guess a default state.
        return;
    };
    if snapshot.glow_aura_of(state.0).is_none() {
        // The data does not declare this capability. That is missing configuration, not "default 0".
        return;
    }
    queue.push(BlockChange {
        world_id: request.world_id,
        position: request.position,
        layer: 0,
        state: request.lit_state,
        cause: BlockChangeCause::Plugin,
        flags: update_flags::DEFAULT,
    });
}
```

*Step 6 — Tests*

- Parsing: valid value, missing field, unknown field, out-of-range value each pass/fail as expected.
- Compilation: the `simple` column reflects only explicit declarations; undeclared states are
  `None`.
- Behavior: prefer pure functions (given input -> expected decision). Do not base assertions on
  "start the server and look at it".

> If you are adding a **derived column** (depends on multiple components or extra context), declare
> it in the `derived` section and mark the components it consumes with `mark_handled!`; otherwise
> the compile-time exhaustiveness check fails.

**Add an ECS system**

Choose the schedule label first (labels live in `sc_utils::schedule`):

| What you are doing | Where it goes |
|---|---|
| Server-wide control plane: lifecycle, routing, announcements, reconcile | Root `Update` |
| Entities, item drops, block ticks, portals, other **gameplay ticks** | `SCGameTick` |
| Player input consumption, visibility sync | `SCMovementInput` |
| Movement broadcast, threshold dedup | `SCMovementBroadcast` |
| Chunk reorder / budgeted send | `SCChunkReorder` / `SCChunkSend` |
| Plugin business events | `SCPluginEventUpdate` |
| Kernel event consumption | `SCEventUpdate` |
| Exit cleanup | `Last` |

**Do not** put gameplay systems in the root `Update`. It is the control plane, not a global write
point for game state.

```rust
use sc_ecs::app::plugin::Plugin;
use sc_ecs::app::App;
use sc_ecs::entity::EntityId;
use sc_ecs::event::Event;
use sc_ecs::params::event::EventReader;
use sc_ecs::params::resource::ResMut;
use sc_ecs::resource::Resource;
use sc_ecs::world::World;
use sc_utils::schedule::SCGameTick;

/// An externally submitted pulse request (observable and droppable).
#[derive(Event, Clone, Copy, Debug)]
pub struct GlowPulse {
    pub entity: EntityId,
}

/// A result event (different type, avoiding same-resource read/write).
#[derive(Event, Clone, Copy, Debug)]
pub struct GlowApplied {
    pub entity: EntityId,
}

/// Per-tick pulse budget (bounded, rule 11).
#[derive(Resource, Default)]
pub struct GlowBudget {
    pub remaining: u32,
}

fn consume_glow_pulses(
    world: World,
    mut budget: ResMut<GlowBudget>,
    mut pulses: EventReader<GlowPulse>,
) {
    for pulse in pulses.read() {
        if budget.remaining == 0 {
            // Bounded: leave the rest for the next tick instead of growing without limit.
            break;
        }
        budget.remaining -= 1;
        // Publish a different event; never send the same type you are reading.
        world.send_event(GlowApplied {
            entity: pulse.entity,
        });
    }
}

pub struct GlowPlugin;

impl Plugin for GlowPlugin {
    fn build(&self, app: &App) {
        app.insert_resource(GlowBudget { remaining: 64 })
            .add_event::<GlowPulse>()
            .add_event::<GlowApplied>()
            .add_systems(SCGameTick, consume_glow_pulses);
    }
}
```

**Add a block change (the correct way to write the world)**

There is exactly one path for block writes: the **owner-local command queue**. Do not mutate `Chunk`
directly, and never write from a worker.

```rust
use sc_block::position::BlockPosition;
use sc_block::write::{update_flags, BlockChange, BlockChangeCause, BlockChangeQueue};
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::MinecraftWorldId;

/// Request a switch to the lit state; returns the request id used to match `BlockChangeResult`.
fn request_crystal_lit(
    queue: &mut BlockChangeQueue,
    world_id: MinecraftWorldId,
    position: BlockPosition,
    lit_state: BlockRuntimeId,
) -> u64 {
    queue.push(BlockChange {
        world_id,
        position,
        layer: 0,
        state: lit_state,
        cause: BlockChangeCause::Plugin,
        flags: update_flags::DEFAULT,
    })
}
```

After a successful commit, the kernel produces a `BlockChanged` fact, and the network layer
translates it into `UpdateBlock`. **Packets are not authoritative facts**; never treat "send
succeeded" as "the world changed".

**Add a protocol packet**

1. Create a file under `crates/sc_network/src/protocol/` by direction, using `BinaryIo` /
   `MinecraftPacket` derives.
2. Field order, varints, presence bits, and enum discriminants must be checked against the **target
   protocol version's** captures/golden fixtures.
3. Add a golden round-trip test: fixed bytes -> struct -> fixed bytes, byte-for-byte equal.
4. The game domain only produces/consumes protocol-independent requests and `NetworkIntent`; it must
   not import packet structs.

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

> The `MinecraftPacket` derive dispatches through a **same-named variant** in `MinecraftPackets`. A
> new packet must also add `ExampleCounter(ExampleCounter)` to that enum, assign a protocol id, and
> confirm its direction; otherwise the derive does not compile. Do not derive it for internal-only
> structs.

> Real packet layouts are rarely "fields straight through": they have constants, conditional
> presence, bit fields, and array counts. Never write protocol code from memory, and never mark a
> packet "supported" without a fixture.

**Add a world-generation feature**

- Generation has three layers: **Base (terrain/climate/density) -> Structure -> Decoration**.
- Heavy CPU work runs on workers and produces **immutable snapshots/fragments**; only the Region
  owner may publish authoritative columns.
- Determinism is mandatory: no dependence on `HashMap` iteration order, thread completion order, or
  system time; random streams need stable IDs and explicit consumption order.
- Changing the algorithm requires changing the **generator descriptor/fingerprint**; existing saves
  must never silently change terrain.
- A performance PR must prove **bit-identical output** (chunk digests for fixed seeds) and provide
  before/after numbers on fixed hardware and a fixed workload.

**Data extension-point index**

| What you want to add | Data location | Compile / consume |
|---|---|---|
| Static block capabilities | `definitions/blocks/<ns>/<path>.block.json` | `sc_packloader::block` component table -> `sc_block` dense columns |
| Item capabilities | Behavior-pack item JSON (`minecraft:item`) | `ItemComponents` in `sc_packloader::item` -> runtime item registry |
| Crafting/furnace recipes | Behavior-pack recipe JSON | `sc_recipe` / runtime recipe snapshot |
| Block drops | Version-pack loot table + `minecraft:loot` reference | Compiled into the drops column, consumed by deterministic rolls |
| World generation | Generator data and descriptor | `sc_worldgen` three layers (Base / Structure / Decoration) |

The principle is always the same: **declare in data, validate at compile time, read the snapshot in
systems**. Do not branch on a concrete identifier in gameplay code.

#### Code Style

**Naming and structure**

- Types `UpperCamelCase`, functions/variables `snake_case`, constants `SCREAMING_SNAKE_CASE`.
- One topic per file; beyond roughly 800 lines, consider a module directory (`mod.rs` +
  submodules).
- Keep public APIs narrow: prefer `pub(crate)` over `pub` when possible.
- Do not simulate class inheritance with `Box<dyn Trait>`; use component composition and data
  tables.

**Doc comments**

Match the surrounding module's doc-comment style. Most existing public items use **bilingual** `///`
comments (Chinese first, English second). New modules may use English-only comments, but do not
rewrite existing comments just to change their language.

```rust
/// Converts seconds to mining ticks (rounded up, at least 1 tick).
///
/// - `seconds`: duration in seconds
pub fn ticks_from_seconds_ceil(seconds: f32) -> i32 { /* ... */ }
```

Comments explain **why** and **the contract** (boundaries, failure semantics, ownership). Do not
restate the code.

**Error handling**

- Library code returns `Result`; error types carry **context**: pack name, file path, field path,
  world/chunk/operation id.
- Never downgrade "corrupt data / unknown format" into air, a default, or `Ok(())`.
- Avoid `unwrap()`/`expect()` on hot paths; startup and invariant checks may use them with clear
  messages.
- For cross-crate error codes, use the `sc_error` derive (`#[derive(ScError)]` +
  `#[sc_error(code = "...")]`).

**Logging**

- Use `log` + `sc_log::t_log!` (localized keys), never `println!`.
- Never print tokens, keys, authentication payloads, or complete player-private data.
- Do not log every tick on high-frequency paths; use counters or sampling.

**`unsafe`**

The workspace allows `unsafe`, but every block must:

1. Have a `// SAFETY:` comment explaining the preconditions.
2. Not be used to bypass the ownership model (especially cross-Region writes or holding locks across
   `await`).
3. Be wrapped in the smallest possible module with a safe public API.

#### Concurrency and Ownership Red Lines

Full rules are in [`AGENTS.md`](AGENTS.md). The most common traps:

1. **One object has exactly one authoritative owner at a time** (chunk, entity, inventory,
   connection).
2. **Workers only prepare results; owners publish.** Stale results are discarded by epoch/instance
   identity.
3. **Pass values across Regions, never shared mutable references.** Queues must be bounded and
   return `Busy`.
4. **ECS locks provide memory safety, not business write permission.**
5. **Do not hold `Res`/`ResMut`/component/chunk/cache guards across `await`.** Take an owned
   snapshot first.
6. **Never read `Events<E>` and call `send_event::<E>` in the same system** (same-resource read/write
   deadlocks).
7. **ECS Events are not reliable queues.** Critical facts go through explicit bounded queues with
   terminal receipts.
8. **No unbounded `spawn`.** Tasks must be registered, cancellable, drainable, and tied to a
   connection/world/runtime lifetime.

#### Testing Requirements

**Minimum bar**

- New logic needs unit tests; a bug fix needs a regression test that reproduces the bug.
- Parsing/compilation changes: cover **valid, missing field, unknown field, out-of-range, duplicate,
  conflict**.
- Protocol changes: golden byte round-trips plus boundaries (truncation, invalid varint, unknown
  packet).
- Deterministic logic: fixed input -> fixed output; never depend on iteration order.

**Where tests live**

- Unit tests: `#[cfg(test)] mod tests` in the same file as the code under test.
- Cross-module/real-data tests: the crate's `tests/` directory or an explicit `*_tests.rs` (for
  example, real-version-pack end-to-end).
- Tests that need real data must be skippable (`#[ignore]` or an explicit skip when data is absent);
  do not make everyone else's environment fail by default.

**Performance changes**

A performance PR must include:

1. **Proof of unchanged output**: digests/hashes for fixed seeds or fixed inputs are identical before
   and after.
2. **A reproducible benchmark**: hardware, build profile (release), thread count, sample size, and
   metrics (CPS, p50/p95/p99, RSS).
3. **A statement that the algorithm is unchanged**: random consumption order, f32 bit patterns, and
   structure placement order must not be "cleaned up" along the way.

> An "optimization" without measurements is treated as a refactor and needs a separate review.

**What unit tests cannot prove**

The following claims **cannot** be supported by unit tests or "I ran it locally". Do not make them
in a pull request:

- A real client can complete login/chunk/teleport/hook-cancellation flows (needs a real Bedrock
  client).
- Recovery after power loss or a crash (needs real disks and failure injection).
- Stability under high concurrency (needs stress tests and multi-player scenarios).
- A specific memory/throughput number (needs fixed hardware and an RSS/allocator baseline).

Unit tests prove that **logic satisfies its contract for given inputs under a test double**. State
the boundary of your evidence precisely.

#### Version Packs and Lockstep Rebuilds

This is the project's most confusing failure mode:

- Dynamic plugins (`.scplugin` / `.so` / `.dll`) share `sc_ecs` resource identity with the host.
  **Resource IDs are derived from type layout**: adding or removing fields on a cross-DLL visible
  resource changes the layout, and old plugins will no longer find that resource.
- Therefore: **any change to a cross-DLL visible type layout must be followed by rebuilding every
  Rust plugin in the version pack**, and the pull request must say "version-pack plugins must be
  rebuilt".
- The C-ABI table (`sc_plugin_api`) is a separate contract: adding/removing function pointers
  requires a version bump or capability negotiation. Do not silently change the V1 layout.

### Improving The Documentation

Documentation is part of the codebase and is reviewed like code.

- Fix stale README instructions, broken links, outdated commands, and incorrect version-pack
  guidance.
- Improve doc comments on public items when the contract is unclear: boundaries, failure semantics,
  ownership, and units.
- Replace vague error messages with actionable ones (pack, file, field, conflict).
- Do not create a parallel design document for a feature that already has one; update the existing
  source of truth.
- Keep documentation in English unless you are editing a module that already uses bilingual
  comments.

If you are unsure where a change belongs, ask in the development QQ group (**1138993589**) or email
**<youzikua@gmail.com>** before writing a large document.

### Generative AI Policy

**AI-assisted contributions are allowed and encouraged**

You may use **generative AI tools** — LLMs, coding agents, completion engines, chat assistants — for
code, tests, documentation, data-conversion scripts, and refactors. This project is explicitly
AI-friendly. Using these tools is **not** a mark of low quality. Submitting output you have not
reviewed **is**.

**Non-negotiable requirements**

1. **You are the author of record.** You must be able to explain what the code does, why it is
   structured that way, what it costs, and how it fails. "The model wrote it" is not an answer.
2. **Verify every symbol against the repository.** Every API, type, field, config key, packet id, and
   NBT key must exist in the codebase. Models hallucinate; the compiler and tests are the authority.
3. **Follow the architecture.** `AGENTS.md` rules 1–12, the data-driven pipeline, ECS composition,
   macros as the single source of truth, Region ownership, and bounded queues are not optional.
   Generated code that ignores them is rejected even if it compiles.
4. **Run the checks yourself.** `cargo check`, targeted `cargo test`, `clippy`, and `fmt`. Report the
   exact commands and results. "The model says it works" is not evidence.
5. **Disclose substantial assistance.** In the pull request, note both the **model** and the **tool** used, along with the scope (for example: "Model: GPT 6.2 Astra; Tool: Codex — drafted the parser, rewrote error handling and tests manually"). Disclosure exists to give reviewers context, not to punish you.
6. **Respect licensing and privacy.** Do not paste code from unknown or incompatible sources. Do not
   send tokens, keys, player data, or private logs to external models.
7. **Keep diffs small and reviewable.** Do not dump a thousand-line generated rewrite. One logical
   change per pull request.

**Pure "vibe coding" is prohibited**

"Vibe coding" here means submitting generated output **without reading, compiling, testing, or
architectural review**. The following are explicitly not acceptable:

- Submitting code you have not read line by line.
- Treating "it compiles" as the only validation.
- Accepting generated APIs that do not exist in this repository.
- Letting a model invent protocol layouts, NBT keys, LevelDB keys, or configuration fields.
- Generated "fixes" that delete tests, weaken assertions, swallow errors, or bypass owner checks.
- Mass-generated pull requests or issues that shift the review burden onto maintainers.
- Using AI to argue a design decision without reading the existing constraints and compatibility
  requirements.

Maintainers may close low-effort generated pull requests without a detailed review. This is not a
judgment about the tool; it is a judgment about unreviewed output.

**Disclosure template**

```markdown
## AI assistance
- Model: <model name / version, e.g. GPT 6.2 Astra>
- Tool: <tool name / version, e.g. Codex>
- Scope: <files or parts>
- Human review: <what you rewrote, verified, or rejected>
- Verification: <commands run and results>
```

**Examples**

| Acceptable | Not acceptable |
|---|---|
| An agent drafts a new dense column and its tests; you read every line, fix the macro wiring, and run the test suite. | Pasting a generated module that calls a nonexistent API such as `world.get_column_mut` without compiling. |
| A model turns a design note into a checklist; you implement each step and verify the APIs. | A generated protocol encoder with guessed field order and no golden fixture. |
| Generating repetitive match arms from a schema, then checking exhaustiveness. | Deleting a failing test because "the model said the test was wrong". |
| Using AI to explain an unfamiliar module, then confirming against the code. | Opening twenty generated pull requests in one day. |

The standard is simple: **AI may accelerate the work; it may not replace understanding,
verification, or ownership.**

---

## Styleguides

### Commit Messages

- Branch from `main`: `feat/xxx`, `fix/xxx`, `refactor/xxx`, `chore/xxx`.
- One pull request does one thing. Do not mix formatting, renaming, and logic changes in one commit.
- Conventional Commits are recommended; English or Chinese summaries are both acceptable:

```
feat(block): add the sc:glow_aura component and dense column
fix(fluid): fix expectation validation for dual-layer waterlogged writes
refactor(worldgen): collapse Y-independent cache keys to (x, z)
test(packloader): add rejection cases for duplicate JSON keys
```

- Do not `--amend` a public branch that has already been pushed; do not force-push someone else's
  branch.

### Pull Requests

**Pull request template**

```markdown
## Motivation
(Why this change is needed; linked issue)

## Changes
(Per crate/file; call out behavior changes and compatibility impact)

## Verification
- [ ] cargo check -p <crate> -j 1
- [ ] cargo test -p <crate> --lib (result: xx passed)
- [ ] New/updated tests: <names>
- [ ] Performance changes: before/after data and output digests

## Risks and rollback
(Save/protocol/plugin-ABI impact; how to roll back)
```

**Pre-submit checklist**

- [ ] No runtime data committed (`target/`, logs, worlds, `.scver`, `*.scplugin`).
- [ ] No tokens, keys, or player-private data.
- [ ] New public items have doc comments.
- [ ] Any "must stay in sync" list is generated by a macro or a compile-time assertion.
- [ ] Failure paths are explicit; no silent fallbacks.
- [ ] No locks held across `await`; no unbounded queues or tasks.
- [ ] Each affected crate passes `cargo check` independently.
- [ ] Any substantial AI assistance is disclosed (see
      [Generative AI Policy](#generative-ai-policy)).

**Review process**

1. Maintainers will give a first round of feedback in reasonable time; architectural disagreements
   move to an issue.
2. Review priority: **correctness > compatibility > maintainability > style**.
3. Authors respond to every comment: change it, explain it, or state clearly why it is not adopted.
4. Merge requires at least one maintainer approval, passing local/CI verification, and no unresolved
   blocking comments.
5. Maintainers may push small fixes (typos, formatting) to your branch; larger edits are agreed
   first.

---

## Join The Project Team

We welcome contributors who want to take on a sustained role — triage, review, subsystem ownership,
version-pack maintenance, or documentation.

There is no formal application form. The usual path is:

1. Land a few focused, well-tested contributions.
2. Participate in issues and reviews with evidence and respect.
3. Ask in the development QQ group (**1138993589**) or email **<youzikua@gmail.com>** if you want to
   take responsibility for an area.

Maintainers look for reliability, architectural judgment, and follow-through more than volume. A
long history of unreviewed generated PRs is not a path to team membership.

---

## FAQ

**Q: My block JSON fails to load, but the fields look correct.**
A: Check: does the path equal the identifier; is `description.states` a complete Cartesian product;
does `sc:protocol_runtime_ids` have exactly the state count; are there duplicate JSON keys; are you
using a removed field? The error message includes the file and field path.

**Q: Why can't I call `chunk.set_block(...)` directly in a system?**
A: It bypasses owner validation, content versions, dirty tracking, and fact publication. Use
`BlockChangeQueue`.

**Q: My system runs in the root `Update`, but reviewers say it is in the wrong place.**
A: The root `Update` is for the server-wide control plane. Gameplay ticks belong in `SCGameTick`,
which will eventually be driven per Region in parallel.

**Q: Why is `Query` order unstable in tests?**
A: `Query` entity order is unspecified. Sort or use an explicit index when you need determinism;
never depend on iteration order.

**Q: Can I change the `Cargo.toml` resolver or bump major dependencies directly?**
A: Open an issue first. The resolver and dependency graph affect the whole workspace build and need a
separate review and regression pass.

**Q: Do performance optimizations really need benchmarks?**
A: Yes. A performance change without a fixed environment and proof of output consistency cannot be
reviewed or protected against regression.

**Q: Can I use AI to write this contribution?**
A: Yes, and it is encouraged. But you must read, verify, compile, test, and be able to defend every
line. Pure vibe coding — submitting generated output without understanding or verification — is
prohibited. See [Generative AI Policy](#generative-ai-policy).

**Q: Where can I ask questions or discuss development?**
A: Join the development QQ group **1138993589**, or email **<youzikua@gmail.com>**. For sensitive
security reports, use email only.

---

<!-- omit in toc -->
## Attribution

This guide is based on the **contributing-gen** template
([Make your own](https://github.com/bttger/contributing-gen)), adapted for SculkBedrock's
architecture, verification discipline, and generative-AI policy. The Code of Conduct is adapted from
[Contributor Covenant](https://www.contributor-covenant.org/) 2.1.

Thank you again for contributing. Doing it right matters more than doing it fast; when you manage
both, this project becomes genuinely usable.
