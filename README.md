<div align="center">
  <a href="https://github.com/SculkBedrock/SculkBedrock">
    <img src="repo_banner.svg" alt="SculkBedrock">
  </a>

  <h3>The next-gen Minecraft: Bedrock Edition server software written in Rust</h3>

  [![English](https://img.shields.io/badge/English-2769da?style=for-the-badge)](README.md)
  [![简体中文](https://img.shields.io/badge/简体中文-1e293b?style=for-the-badge)](README_zh_CN.md)

  <p>
    <a href="https://feedback.minecraft.net/hc/en-us/sections/360001186971-Release-Changelogs">
      <img src="https://img.shields.io/badge/Minecraft-v26.40_(Bedrock)-2ea44f?style=flat-square" alt="Minecraft">
    </a>
    <a href="https://www.rust-lang.org/">
      <img src="https://img.shields.io/badge/Rust-2021-dea584?style=flat-square&logo=rust&logoColor=white" alt="Rust">
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/github/license/sculkbedrock/sculkbedrock?style=flat-square" alt="GitHub License">
    </a>
    <a href="https://github.com/SculkBedrock/SculkBedrock/actions/workflows/build.yml">
      <img src="https://img.shields.io/github/actions/workflow/status/SculkBedrock/SculkBedrock/build.yml?style=flat-square&logo=githubactions&logoColor=white" alt="GitHub Actions">
    </a>
    <a href="https://github.com/SculkBedrock/SculkBedrock/stargazers">
      <img src="https://img.shields.io/github/stars/SculkBedrock/SculkBedrock?style=flat-square&logo=github" alt="GitHub Stars">
    </a>
    <a href="https://github.com/SculkBedrock/SculkBedrock/issues">
      <img src="https://img.shields.io/github/issues/SculkBedrock/SculkBedrock?style=flat-square&logo=github" alt="GitHub Issues">
    </a>
    <a href="https://github.com/SculkBedrock/SculkBedrock/pulls">
      <img src="https://img.shields.io/github/issues-pr/SculkBedrock/SculkBedrock?style=flat-square&logo=github" alt="GitHub Pull Requests">
    </a>
    <a href="#-feedback--contact">
      <img src="https://img.shields.io/badge/QQ%20Group-1138993589-12B7F5?style=flat-square&logo=tencent-qq&logoColor=white" alt="QQ Group">
    </a>
    <a href="https://app.codacy.com/gh/SculkBedrock/SculkBedrock/dashboard?utm_source=gh&utm_medium=referral&utm_content=&utm_campaign=Badge_grade">
      <img src="https://app.codacy.com/project/badge/Grade/83187f62d59b4e8fa88455021ea2fe5a" alt="Codacy Badge">
    </a>
  </p>

  <p>
    <a href="#-introduction">Introduction</a> •
    <a href="#-features">Features</a> •
    <a href="#-getting-started">Getting Started</a> •
    <a href="#-current-progress">Progress</a> •
    <a href="#-special-thanks">Thanks</a> •
    <a href="#-feedback--contact">Feedback & Contact</a>
  </p>
</div>

---

## 🎉 Introduction

**SculkBedrock** is a third-party server software for **Minecraft: Bedrock Edition** written in Rust.

Built around an **ECS architecture**, **data-driven definitions**, **hot-loading**, and an **ultra-fast chunk generator**, it aims to bring modern concurrency and modular design to Bedrock servers.

> [!IMPORTANT]
> **Early Development Notice**
>
> This project is in a very early stage of development. It contains **unknown bugs** and **many unimplemented features**. There is no official release yet — **do not use it in production**.
>
> Due to the **long development timeline, the author's own skill level, and school commitments**, this project may have **architectural or logic flaws**. PRs and issues to improve and fix them are very welcome!

---

## 🎶 Features

| Category                              | Highlights                                                                                                                                                                                                             |
|:--------------------------------------|:-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| **🧩 ECS Architecture**               | Designed around ECS to match modern MCBE server patterns (as Mojang increasingly adopts ECS), enhanced with **async / multi-threading** to utilize multi-core CPUs. *(SC ECS partially references Bevy ECS and hecs.)* |
| **📦 Version Packs**                  | Switch server game versions effortlessly via `.scver` version packs without downloading separate server binaries. Customize game data freely.                                                                          |
| **🧱 Data-Driven Blocks & Items**     | Compatible with official MCBE **data-driven** formats, plus a dedicated **Block JSON** format.                                                                                                                         |
| **🌿 Vanilla Gameplay**               | Strives to support vanilla mechanics as closely as possible for a near-vanilla experience.                                                                                                                             |
| **⚡ Multi-Threaded Chunk Pipeline**  | Ultra-fast chunk generation pipeline reaching up to **741.3 CPS**.                                                                                                                                                     |
| **🧵 Native Async & Multi-Threading** | Network I/O and game logic execute concurrently through the scheduler for smooth tick pacing.                                                                                                                          |
| **📡 Intent-Based Networking**        | Decouples gameplay logic from wire/protocol handling via intents, preventing cross-layer interference.                                                                                                                 |
| **🔌 MCBE Addon Compatibility**       | Built-in **Molang** and **JavaScript** interpreters for running official MCBE addons, with potential future support for **Minecraft: China Edition** Python plugins.                                                   |
| **🛠️ Dual Plugin System**             | Coexisting **Rust built-in plugins** and **C-ABI dynamic library plugins**, with TypeScript plugin support under consideration.                                                                                        |
| **🖥️ Sleek TUI Interface**            | No idea what it's for, but it looks awesome anyway.                                                                                                                                                                    |

> <sup>\* The chunk generation system does not yet implement all planned features; throughput may decrease once feature-complete.</sup><br>
> <sup>\* Benchmark measured on an Apple M6 chip and does not represent its ultimate generation speed.</sup><br>
> <sup>\* Test condition: 11 threads, full generation of 317 chunks.</sup>

---

## 🎆 Getting Started

### Prerequisites

You need **Cargo** and the Rust toolchain to build SculkBedrock: [Download Rust](https://www.rust-lang.org/learn/get-started).

### 1. Get a Version Pack *(Required)*

The server **requires a version pack** to start and accept players.

1. Download a pack from [VersionPack](https://github.com/SculkBedrock/VersionPacks) on GitHub, **or let the server automatically download it on startup**.
2. If downloading manually, place the `.scver` file into the `version_packs/` directory.
3. Plugin sources inside the version-pack repository live under `crates/sc_vanilla` — you can compile and package them into the version pack's `plugins` directory, **or download pre-built artifacts directly from GitHub Actions**.

### 2. Configuration

- Configure ports, MOTD, view distance, per-tick chunk budget, and spawn threshold in [`server_properties.toml`](server_properties.toml).

### 3. Build & Run

> [!TIP]
> You can also download the **latest SculkBedrock builds** and **version-pack built-in plugins** directly from **GitHub Actions** artifacts without compiling from source.

```shell
# Run directly
cargo run -p sc_bootstrap
```

```shell
# Type-check or build only
cargo check -p sc_bootstrap
cargo build -p sc_bootstrap
```

---

## ✅ Current Progress

<details open>
<summary><strong>🌐 Network</strong></summary>

- [x] Basic protocol packet implementation
- [x] Login and spawn
- [x] Chunk subscribe / encode / ordered-delivery loop with receipts *(partially complete, to be evaluated)*
- [ ] ⏸️ **(in progress, major feature, to be evaluated)** Data-driven, ECS-based ProtoBuf network protocol format
- [ ] Complete protocol packet implementation

</details>

<details open>
<summary><strong>🎮 Game Logic</strong></summary>

- [x] Item recipe crafting *(partially complete)*
- [x] Entity fall damage calculation / hunger *(partially complete)*
- [x] ⏸️ **(in progress)** Crafting table / furnace / stonecutter block functions
- [x] ⏸️ **(in progress)** Item durability
- [x] ⏸️ **(in progress)** Ender chest / chest / dispenser / dropper container block functions
- [ ] ⏸️ **(in progress)** Item drop collision
- [ ] Item enchantments / values

</details>

<details open>
<summary><strong>🧱 Blocks & Other Features</strong></summary>

- [x] ⏸️ **(in progress)** Block Entity support
- [ ] Functional blocks
- [ ] ⏸️ **(in progress)** Plugin system
- [ ] Molang interpreter

</details>

---

## 🙏 Special Thanks

Thanks to the following open-source projects for reference and inspiration on protocols, storage, worldgen, and server architecture *(in no particular order)*:

| Project                                                                   | License              | Notes                     |
|:--------------------------------------------------------------------------|:---------------------|:--------------------------|
| [CloudburstMC/Nukkit](https://github.com/CloudburstMC/Nukkit)             | `GPL-3.0`            | —                         |
| [PowerNukkit/PowerNukkit](https://github.com/PowerNukkit/PowerNukkit)     | `GPL-3.0`            | —                         |
| [PowerNukkitX/PowerNukkitX](https://github.com/PowerNukkitX/PowerNukkitX) | `LGPL-3.0`           | —                         |
| [pmmp/PocketMine-MP](https://github.com/pmmp/PocketMine-MP)               | `LGPL-3.0`           | —                         |
| [JSPrismarine/JSPrismarine](https://github.com/JSPrismarine/JSPrismarine) | `MPL-2.0` / `MIT`    | —                         |
| [NetrexMC](https://github.com/NetrexMC)                                   | `Apache-2.0`         | `rak-rs` & `binary-utils` |
| [Pumpkin-MC/Pumpkin](https://github.com/Pumpkin-MC/Pumpkin)               | `GPL-3.0`            | World generator           |
| [bevyengine/bevy](https://github.com/bevyengine/bevy)                     | `MIT` / `Apache-2.0` | —                         |

---

## 👉 Feedback & Contact

Bug reports and suggestions are always welcome! When opening an issue, please include:

- Version-pack identity & protocol version
- Relevant logs and reproduction steps

**Contact & Community:**

- Maintainer Email: **<youzikua@gmail.com>**
- Development QQ Group: **1138993589**

> [!CAUTION]
> **Never** paste login tokens from logs into public issues or discussions.

---

## 📄 License

Unless otherwise specified, this project is open-source under the **LGPL-3.0** license. See [`LICENSE`](LICENSE) for details.

## ⚖️ Disclaimer

> **This project is not affiliated with Mojang AB, Microsoft, or NetEase. No decompilation or cracking of their games/software was performed. All code is based on public documentation and open-source projects.**
