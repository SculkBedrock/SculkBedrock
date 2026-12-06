<!-- omit in toc -->
<div align="center">
  <h1>🤝 为 SculkBedrock 做贡献</h1>
  <p><strong>感谢您抽出宝贵时间为本项目做出贡献！❤️</strong></p>

  [![English](https://img.shields.io/badge/English-1e293b?style=for-the-badge)](CONTRIBUTING.md)
  [![简体中文](https://img.shields.io/badge/简体中文-2769da?style=for-the-badge)](CONTRIBUTING_zh_CN.md)

  <p>
    <a href="CODE_OF_CONDUCT_zh_CN.md">
      <img src="https://img.shields.io/badge/行为准则-Contributor_Covenant_2.1-2769da?style=flat-square" alt="行为准则">
    </a>
    <a href="LICENSE">
      <img src="https://img.shields.io/github/license/sculkbedrock/sculkbedrock?style=flat-square" alt="许可证">
    </a>
    <a href="AGENTS.md">
      <img src="https://img.shields.io/badge/架构宪章-AGENTS.md-1e293b?style=flat-square" alt="架构宪章">
    </a>
  </p>
</div>

我们鼓励并珍视任何形式的贡献。请查阅[目录](#目录)以了解不同的参与方式以及本项目的处理流程。在提交贡献前，请务必阅读相关章节——这将大大减轻维护者的工作负担，并让所有参与者的协作体验更加顺畅。社区期待您的贡献！🎉

> [!TIP]
> **支持 SculkBedrock 的其他方式**
>
> - ⭐ 为仓库点亮 Star
> - 📣 向其他 Bedrock 服务端开发者分享本项目
> - 🔗 在您自己的项目 README 中提及或引用本项目
> - 💬 在本地技术交流或朋友/同事间推荐本项目

### 📬 联系方式与社区

| 渠道 | 详情 |
| :--- | :--- |
| **维护者邮箱** | **<youzikua@gmail.com>** |
| **开发交流 QQ 群** | **1138993589** |

<!-- omit in toc -->
## 目录

- [行为准则](#行为准则)
- [我有问题想咨询](#我有问题想咨询)
- [我想参与贡献](#我想参与贡献)
  - [法律声明](#法律声明)
  - [报告 Bug](#报告-bug)
  - [提出改进建议](#提出改进建议)
  - [你的第一次代码贡献](#你的第一次代码贡献)
  - [改进文档](#改进文档)
  - [生成式 AI 政策](#生成式-ai-政策)
- [代码与提交规范](#代码与提交规范)
  - [提交信息（Commit Messages）](#提交信息commit-messages)
  - [Pull Requests](#pull-requests)
- [加入项目团队](#加入项目团队)
- [常见问题（FAQ）](#常见问题faq)
- [致谢与来源](#致谢与来源)

---

## 行为准则

本项目及所有参与者均受 [SculkBedrock 行为准则](CODE_OF_CONDUCT_zh_CN.md) 约束。参与本项目即表示您同意遵守该准则。如遇不可接受的行为，请发送邮件至 **<youzikua@gmail.com>** 进行举报。

---

## 我有问题想咨询

> 如果您想提问，我们默认您已先阅读过 [README_zh_CN.md](README_zh_CN.md) 并搜索过现有 Issue。

提问前，建议先搜索现有 Issue，看看是否已有解答；若找到相关 Issue 但仍需进一步澄清，可以在该 Issue 下留言。也可以先尝试在互联网上搜索。

如果仍需提问，我们建议您：

- 提交一个标题清晰、上下文尽可能完整的 Issue。
- 或在开发交流 QQ 群中提问：**1138993589**。
- 或发送邮件联系维护者：**<youzikua@gmail.com>**（涉及敏感内容请使用邮件）。
- 提问时请附上：版本包身份、协议版本、构建类型（debug/release）、操作系统以及您已经尝试过的排查步骤。

如果问题实际上属于 Bug 报告或功能请求，请使用下方对应的模板，以便我们正确跟踪。

---

## 我想参与贡献

### 法律声明

> 向本项目提交贡献时，您必须同意：您所提交的内容 100% 由您原创编写，您拥有提交该内容所需的全部权利，且同意该内容按本项目的开源许可证对外提供。
>
> 本项目默认采用 **LGPL-3.0** 开源，详见 [`LICENSE`](LICENSE)。您提交的代码、数据与文档均以同一许可证发布。若您参考了第三方代码或数据，请在 Pull Request 中注明来源与许可证，并确认其与 LGPL-3.0 兼容。
>
> **严禁**提交从商业软件、闭源服务端或反编译产物中复制的内容。本项目仅基于公开文档、公开数据格式与开源实现。

### 报告 Bug

<!-- omit in toc -->
#### 提交 Bug 报告前

一份高质量的 Bug 报告不应让维护者反复追问基础信息。请先仔细排查、收集信息并详细描述问题，提前完成以下步骤有助于更快修复问题：

- 确保您使用的是最新代码和最新版本包。
- 确认这确实是 Bug，而非环境配置问题（例如版本包不兼容、协议版本不匹配、缺少 `level.dat` 等）。请先阅读 [README_zh_CN.md](README_zh_CN.md) 及相关代码/测试。
- 搜索 Issue 列表，确认是否已有人报告过（或已解决）相同问题。
- 收集与 Bug 相关的信息：
  - 堆栈跟踪（Stack trace / backtrace）。
  - 操作系统、平台及版本（Windows、Linux、macOS；x86 或 ARM）。
  - Rust 工具链版本、构建类型（debug/release）与 CPU 核心数。
  - SculkBedrock 本体、版本包（`VersionPacks`）以及所用插件的精确 Commit 编号（或 Release 标签）。
  - 版本包身份与协议版本（例如 `Vanilla-1.26.40` / `bedrock:2168`）。
  - 相关的输入与输出数据。
  - 是否可以稳定复现，以及旧版本是否存在不同表现。
  - 若为性能问题：CPS/TPS、视距、玩家数量与线程数。

<!-- omit in toc -->
#### 如何提交一份高质量的 Bug 报告？

> [!CAUTION]
> **切勿**在公开 Issue 中报告安全相关问题、漏洞或包含敏感信息的 Bug，请改用邮件发送至 **<youzikua@gmail.com>**。

我们使用 GitHub Issues 跟踪 Bug 与错误。遇到问题时：

- 提交 Issue。在尚未确认是否为 Bug 前，请勿过早打上 Bug 标签。
- 说明**预期行为**与**实际观察到的行为**。
- 提供尽可能完整的上下文，并写明他人可执行的**复现步骤**（通常包括最小复现示例、相关配置与精确的版本包）。
- 附上上一节收集到的环境与日志信息。
- 发帖前请**脱敏**日志中的 token、密钥、IP 地址与玩家隐私数据。

提交之后：

- 项目团队会进行分诊（triage）并添加标签。
- 团队成员会尝试按您的步骤复现。若缺乏复现步骤或无法明显复现，团队会请求补充并标记为需要复现；无法复现的 Bug 将不会被处理。
- 确认可复现后，Issue 会被标记为待修复（`Status: Confirmed`），并可能获得额外标签（如 `Priority: Critical`）。
- 欢迎直接提交修复；请参阅[你的第一次代码贡献](#你的第一次代码贡献)。

<!-- omit in toc -->
#### 报告安全问题

**请勿**在公开 Issue 中披露可被利用的漏洞（如鉴权绕过、权限提升、远程崩溃、刷物品漏洞等）。请使用私密渠道：

- 发送邮件至 **<youzikua@gmail.com>**，或
- 在仓库中使用 GitHub Private Security Report / Security Advisory。

请附上影响范围、受影响的版本/协议以及复现条件。维护者将尊重报告人隐私并协调披露流程。

### 提出改进建议

本节指导您如何提交改进建议，**包括全新功能以及对现有功能的微调**。遵循这些指引有助于维护者和社区理解您的想法并关联相关讨论。

<!-- omit in toc -->
#### 提交改进建议前

- 确保您使用的是最新代码和最新版本包。
- 阅读 [README_zh_CN.md](README_zh_CN.md) 与相关代码，确认该功能是否已经存在或明确不在支持范围内。
- 搜索 Issue 列表，查看是否已有相同建议。若已有，请在原 Issue 下评论，不要重复新建。
- 评估该想法是否符合项目定位与架构目标。这是一个数据驱动、基于 ECS 的服务端；与架构相悖的设计（硬编码方块/物品行为、全局单线程提交写入、无界队列、在游戏域中编写协议逻辑）将不会被接受。
- 请考虑该特性是否对大多数用户有价值。如果仅针对少数特定场景，建议通过 Add-on 或插件实现。

<!-- omit in toc -->
#### 如何提交一份高质量的改进建议？

改进建议通过 GitHub Issues 进行跟踪：

- 使用**清晰且具描述性的标题**。
- 尽可能详细地提供**分步描述**。
- **描述当前行为**并**说明您期望的行为**及其原因；同时说明为何现有替代方案无法满足需求。
- 说明该改动如何融入现有架构：由什么数据驱动、哪些系统消费、由哪个所有者发布、边界限制是什么。
- **解释为什么该改进对大多数用户有用**。可以引用其他项目的优秀实现作为灵感，但不能代替具体设计。
- 若涉及 UI 或视觉改动，请附上截图或录屏。

> [!NOTE]
> 提交 Issue 时请优先使用 [`.github/ISSUE_TEMPLATE/`](.github/ISSUE_TEMPLATE/) 下的表单模板。维护者会使用 `Status: *`、`Type: *`、`Priority: *`、`Area: *`、`OS: *` 以及 `Good First Issue` / `Help Wanted` 标签进行分诊管理。

### 你的第一次代码贡献

本节包含：

- [开始之前](#开始之前)
- [环境与构建](#环境与构建)
- [仓库结构图](#仓库结构图)
- [三条核心设计公理](#三条核心设计公理)
- [常见开发范式](#常见开发范式)
- [代码风格](#代码风格)
- [并发与所有权红线](#并发与所有权红线)
- [测试要求](#测试要求)
- [版本包与联动重编](#版本包与联动重编)

#### 开始之前

- 对于 Bug、崩溃与协议不兼容问题，请先搜索现有 Issue。
- 对于新功能，在写代码前请先开 Issue 描述其**动机、边界以及与现有架构的关系**。
- 大型改动（跨 crate 重构、协议布局变更、存档格式变更、调度模型变更）必须**先设计、后实现**。跳过设计步骤的 PR 很可能会被拆分或关闭。
- 请阅读 [`AGENTS.md`](AGENTS.md)。它是本项目的架构宪章（同时也是 AI 协作者的工作协议），所有 Pull Request 都必须满足其中的约束。

适合新手的贡献方向：

- 补充单元测试与 Golden 测试夹具，尤其是解析、编解码与确定性路径。
- 改进错误信息：将“静默回退/返回默认值”替换为**带有路径上下文的显式失败**。
- 将硬编码的方块/物品名称替换为从编译后的快照中读取。
- 完善小段文档、示例版本包以及调试命令。

本项目**不接受**的改动：

- 为让构建变绿而弱化断言、删除失败测试或把错误吞掉返回默认值。
- 未经测量就宣称性能提升，或静默改变热路径行为。
- 破坏存档兼容性（LevelDB key、NBT 布局、调色板/哈希规则）的“顺手重构”。
- 为几十行就能解决的问题引入重型依赖（如需引入请先在 Issue 讨论）。
- 未经人工审查的 AI 生成代码（“纯 vibe coding”）或无视项目架构的生成代码——详见[生成式 AI 政策](#生成式-ai-政策)。

#### 环境与构建

**工具链**

- Rust stable（edition 2021）。安装方式：<https://www.rust-lang.org/tools/install>。
- 推荐安装 `rustfmt` 与 `clippy` 组件。
- 工作区**刻意**固定了 `resolver = "1"`：调整它会重新解析 feature 与依赖图，需要单独评审。

**运行前置条件**

1. **版本包（必需）**：没有版本包服务端无法启动。请将 `.scver` 文件放入 `version_packs/`。
2. **世界数据**：至少准备一个包含 `level.dat` 的世界目录（例如 `worlds/OverWorld/level.dat`）。
3. **配置文件**：端口、MOTD、视距、每 tick 区块预算与出生阈值位于 `server_properties.toml`。

**常用命令**

```bash
# 类型检查（日常最快反馈；低内存机器可加 -j 1）
cargo check -p sc_bootstrap -j 1

# 仅检查您修改的 crate
cargo check -p sc_block -j 1
cargo check -p sc_packloader -j 1

# 定向单元测试（推荐；不要每次都跑整个 workspace）
cargo test -p sc_block --lib
cargo test -p sc_packloader --lib
cargo test -p sc_game --lib

# 运行服务端
cargo run -p sc_bootstrap

# Release 构建（重新测量性能改动时必须使用）
cargo build --release -p sc_bootstrap
```

> [!NOTE]
> **验证纪律**：默认验证方式为**增量 check + 定向单元测试**。除非您的改动确实涉及端到端路径，否则不要启动服务端，也不要运行完整集成测试套件。请在 PR 中准确说明您运行了哪些命令以及结果。

**格式化与静态检查**

```bash
cargo fmt --all
cargo clippy -p <crate-you-changed> --all-targets
```

工作区 lint 配置位于根目录 `Cargo.toml` 的 `[workspace.lints]` 下。`unsafe_code` 和 `missing_docs` 当前为 `allow`，但这不代表可以随意编写：每个 `unsafe` 块都必须有安全论证与注释；公开条目应编写文档注释。

#### 仓库结构图

```text
crates/
  sc_ecs/            异步 ECS：World / App / Schedule / SystemParam / Region
  sc_ecs_macros/     Resource / Component / Event / ScheduleLabel / async_system 宏
  sc_binary/         二进制 I/O 与 BinaryIo 派生宏（Bedrock 线协议基础）
  sc_nbt/            NBT（Java / Bedrock / network 方言）
  sc_raknet/         RakNet 传输层
  sc_network/        Bedrock 协议、连接状态、区块分发、intent -> packet
  sc_packloader/     版本包/行为包加载、JSON schema、组件注册表、bundle
  sc_block/          方块机制：注册表、致密快照列、变更队列、流体/植物/工作站
  sc_item/           物品、堆叠、玩家背包
  sc_entity/         实体生成与管理
  sc_world/          区块/列、LevelDB 存储、生成器接口、写回
  sc_worldgen/       三层世界生成（Base / Structure / Decoration）与噪声内核
  sc_game/           游戏逻辑：方块交互、移动、传送、容器、饥饿、Region 运行时
  sc_command/        命令注册与分发
  sc_plugin/         动态插件加载与生命周期
  sc_plugin_api/     C-ABI 宿主 API（带版本控制的函数表）
  sc_bootstrap/      进程入口、插件装配、启动顺序
  sc_vanilla/        版本包插件源码（示例与原版实现）
```

> 宏 crate（`sc_ecs_macros`、`sc_binary_macros`、`sc_network_macros`、`sc_packloader_macros` 等）位于其父 crate 目录下，例如 `crates/sc_ecs/sc_ecs_macros`。

简化依赖方向：

```text
sc_bootstrap -> sc_game -> sc_world -> sc_worldgen
      |             |          |
      |             +-- sc_block / sc_item / sc_entity / sc_command
      |             +-- sc_network -> sc_raknet / sc_binary / sc_nbt
      +-- sc_packloader -> sc_block (编译期数据) / sc_item
```

**硬性约束：**

- 游戏域**不得**依赖具体数据包类型，协议差异留在 `sc_network`。
- `sc_block` 不得硬编码具体方块名称（`minecraft:air` / `minecraft:unknown` 哨兵除外），行为来源于版本包数据与插件。
- `sc_network` 不得直接修改权威世界状态（方块、背包、区块），只能生产或消费意图（Intent）。

#### 三条核心设计公理

**1. 组合优于继承**

普通方块不是 ECS 实体（地图方块使用调色板存储），但**方块实体（Block Entity）是纯粹的 ECS 实体**。不要编写 `abstract class ChestBlockEntity`；箱子是由多个组件组合而成的：

```rust
// 概念示意：箱子 = 身份 + 容器 + 可选名称 + 未知 NBT 暂存 + 脏标记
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
    /// 由客户端或外部工具写入、当前代码不理解的 NBT。
    /// 原样保留并在写回时完整输出。
    pub raw: Vec<(String, sc_nbt::NbtValue)>,
}
```

新增一种容器应当意味着“一组不同的组件”，而不是“一个新的子类”。

**2. 数据驱动：JSON -> 编译 -> 只读快照 -> 致密列**

热路径**不读 JSON、不做字符串查找、不查 HashMap**。管线是固定的：

```text
版本包 JSON
  -> sc_packloader：发现、有界读取、schema 解析、带路径上下文的诊断
  -> sc_block / sc_item：语义校验与编译
  -> Arc<immutable snapshot>：状态表 + 按 BlockStateId 索引的固定致密列
  -> systems：仅做数组索引
```

方块定义文件（`definitions/blocks/<namespace>/<path>.block.json`）示例：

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

必须牢记的契约：

- 状态集合是 `description.states` 值域的**笛卡尔积**（`description.default_states` 为兼容别名）。默认状态是每个属性的**第一个声明值**（规范索引 0）；没有单独的默认状态字段。
- 规范状态顺序：属性名升序 -> 按声明顺序排列的值 -> 行主序，最右侧属性变化最快。`sc:protocol_runtime_ids` 与该顺序**逐项一一对应**，绝不通过排序推导。
- `minecraft:air` 必须存在且为单一空状态；缺少 air 会导致整个包加载失败。
- `minecraft:loot` 仅接受字符串路径或 `{ "table": "..." }` 对象，不要发明第三种格式。
- 未知字段、重复 JSON 键、路径与 identifier 不匹配、`protocol_runtime_ids` 长度不符**一律显式报错**。绝不允许“看起来支持”或静默填充默认值。

消费方只读取快照：

```rust
use sc_block::block_json::BlockJsonRegistry;
use sc_block::registry::BlockStateRegistry;
use sc_world::chunk::BlockRuntimeId;

/// 返回运行时状态的挖掘耗时（秒）；未声明时返回 `None`（由调用方决定显式回退策略）。
fn mining_seconds(world: &sc_ecs::world::World, runtime_id: BlockRuntimeId) -> Option<f32> {
    let snapshot = world.get_resource::<BlockJsonRegistry>()?.get()?;
    let state = world
        .get_resource::<BlockStateRegistry>()?
        .by_runtime_id(runtime_id)?;
    snapshot.mining_seconds_of(state.0)
}
```

**3. 宏是单一事实来源，而非语法糖**

凡是必须在多个地方保持同步的列表，都应通过宏来生成，使遗漏条目变成**编译期错误**而非静默运行时回退。典型例子是方块快照的致密列：在 `define_block_columns!` 中新增一行，字段、容量、行写入、长度断言及独立列解码都会自动生成。若您在 `sc_packloader` 中注册了组件却忘记在此声明编译策略，`assert_all_components_compiled!` 会直接让编译失败。

```rust
// crates/sc_block/src/block_json/columns.rs（节选，真实形态）
define_block_columns! {
    simple {
        light_emission: Option<u8> = LightEmission => |l: LightEmission| Some(l.0),
        // 新增一行 -> 快照自动获得一列。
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

检验标准：如果您发现自己在手写两份“必须保持同步”的列表，请用宏或 `const` 断言替代。

#### 常见开发范式

**新增一个方块组件（端到端）**

假设您想新增 `sc:glow_aura`，为方块赋予发光半径。

*第 1 步 — 在 `sc_packloader` 中定义组件结构体*（`crates/sc_packloader/src/block/component.rs`）：

```rust
use sc_ecs::component::Component;
use serde::Deserialize;

/// 发光光环半径（服务端游戏逻辑数据）。
#[derive(Clone, Component, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct GlowAura {
    /// 半径（单位：方块）。
    pub radius: u8,
}
```

*第 2 步 — 在组件表中注册*（`crates/sc_packloader/src/block/mod.rs` 的 `components_export![...]`）：

```rust
GlowAura = "sc:glow_aura",
```

*第 3 步 — 在 `sc_block` 中声明致密列*（`crates/sc_block/src/block_json/columns.rs` 的 `define_block_columns!`）：

```rust
glow_aura: Option<u8> = GlowAura => |g: GlowAura| Some(g.radius),
```

*第 4 步 — 添加只读访问器*（`crates/sc_block/src/block_json/snapshot.rs`）：

```rust
/// 发光光环半径（`sc:glow_aura`；`None` 表示未声明）。
pub fn glow_aura_of(&self, index: u32) -> Option<u8> {
    self.glow_aura.get(index as usize).copied().flatten()
}
```

*第 5 步 — 消费它（读取快照、入队变更，绝不直接写入世界）*：

```rust
use sc_block::block_json::BlockJsonRegistry;
use sc_block::registry::BlockStateRegistry;
use sc_block::write::{update_flags, BlockChange, BlockChangeCause, BlockChangeQueue};
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::MinecraftWorldId;

/// 点亮光环的游戏请求（由命令、交互或计划 tick 产生）。
pub struct GlowLitRequest {
    pub world_id: MinecraftWorldId,
    pub position: sc_block::position::BlockPosition,
    pub runtime_id: BlockRuntimeId,
    pub lit_state: BlockRuntimeId,
}

/// 由系统每 tick 调用：只有声明了 `sc:glow_aura` 的状态才允许点亮。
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
        // 未注册的 runtime id：显式放弃，绝不猜测默认状态。
        return;
    };
    if snapshot.glow_aura_of(state.0).is_none() {
        // 数据未声明该能力：属于缺失配置，而非“默认为 0”。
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

*第 6 步 — 测试*

- 解析：合法值、缺失字段、未知字段、越界值均按预期通过或失败。
- 编译：`simple` 列仅反映显式声明；未声明的状态为 `None`。
- 行为：优先测试纯函数（给定输入 -> 预期决策）。不要依赖“启动服务端看一眼”作为断言。

> 若您添加的是**派生列**（依赖多个组件或额外上下文），请将其声明在 `derived` 区块，并用 `mark_handled!` 标记其消费的组件；否则编译期穷尽性检查会失败。

**新增一个 ECS 系统**

先选择调度标签（标签定义在 `sc_utils::schedule`）：

| 用途 | 所属调度阶段 |
| :--- | :--- |
| 全服控制面：生命周期、路由、公告、协调 | 根 `Update` |
| 实体、掉落物、方块 tick、传送门及其他**游戏逻辑 tick** | `SCGameTick` |
| 玩家输入消费、可见性同步 | `SCMovementInput` |
| 移动广播、阈值去重 | `SCMovementBroadcast` |
| 区块重排 / 按预算发送 | `SCChunkReorder` / `SCChunkSend` |
| 插件业务事件 | `SCPluginEventUpdate` |
| 内核事件消费 | `SCEventUpdate` |
| 退出清理 | `Last` |

**严禁**将游戏逻辑系统注册到根 `Update`。它是控制面，而非游戏状态的全局写入点。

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

/// 外部提交的脉冲请求（可观测、可丢弃）。
#[derive(Event, Clone, Copy, Debug)]
pub struct GlowPulse {
    pub entity: EntityId,
}

/// 结果事件（使用不同类型，避免同一资源的读写冲突）。
#[derive(Event, Clone, Copy, Debug)]
pub struct GlowApplied {
    pub entity: EntityId,
}

/// 每 tick 脉冲预算（有界，遵循规则 11）。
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
            // 有界：剩余留到下一 tick 处理，避免无限制增长。
            break;
        }
        budget.remaining -= 1;
        // 发布不同类型的事件；切勿在同一系统中读写同一事件类型。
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

**新增方块变更（写入世界的正确方式）**

方块写入只有唯一路径：**所有者本地命令队列**。不要直接修改 `Chunk`，也绝不要从工作线程写入。

```rust
use sc_block::position::BlockPosition;
use sc_block::write::{update_flags, BlockChange, BlockChangeCause, BlockChangeQueue};
use sc_world::chunk::BlockRuntimeId;
use sc_world::manager::MinecraftWorldId;

/// 请求切换至点亮状态；返回用于匹配 `BlockChangeResult` 的请求 ID。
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

成功提交后，内核会生成 `BlockChanged` 事实，网络层再将其翻译为 `UpdateBlock`。**数据包不是权威事实**；切勿把“发送成功”等同于“世界已变更”。

**新增协议数据包**

1. 在 `crates/sc_network/src/protocol/` 下按方向创建文件，使用 `BinaryIo` / `MinecraftPacket` 派生宏。
2. 字段顺序、varint、存在位（presence bits）和枚举判别值必须对照**目标协议版本**的抓包 / Golden 夹具进行核对。
3. 添加 Golden 往返测试：固定字节 -> 结构体 -> 固定字节，逐字节完全一致。
4. 游戏域仅生产/消费与协议无关的请求和 `NetworkIntent`，不得导入数据包结构体。

```rust
use sc_binary::interfaces::{Reader, Writer};
use sc_binary::BinaryIo;
use sc_network_macros::MinecraftPacket;

/// 示例：发往客户端的计数器数据包（字段顺序即线协议顺序）。
#[derive(Clone, Debug, BinaryIo, MinecraftPacket)]
pub struct ExampleCounter {
    pub counter: u32,
}
```

> `MinecraftPacket` 派生宏通过 `MinecraftPackets` 中的**同名变体**进行分发。新增数据包时还需将该变体添加到该枚举中、分配协议 ID 并确认方向，否则无法编译。不要为仅内部使用的结构体派生该宏。

> 真实数据包布局很少是“字段直通”：它们通常包含常量、条件存在位、位域和数组长度。切勿凭记忆编写协议代码，也不要在没有测试夹具的情况下将某个数据包标记为“已支持”。

**新增世界生成特性**

- 世界生成分为三层：**Base（地形/气候/密度）-> Structure（结构）-> Decoration（装饰）**。
- 重度 CPU 计算在工作线程上运行并产出**不可变快照/片段**；只有 Region 所有者才能发布权威区块列。
- 必须保证确定性：不得依赖 `HashMap` 迭代顺序、线程完成顺序或系统时间；随机流需要稳定的 ID 与显式消费顺序。
- 修改算法必须同步修改**生成器描述符/指纹**；现有存档绝不能静默改变地形。
- 性能优化 PR 必须证明**输出逐位一致**（固定种子的区块摘要），并提供固定硬件与固定负载下的前后对比数据。

**数据扩展点索引**

| 想添加的内容 | 数据位置 | 编译 / 消费方式 |
| :--- | :--- | :--- |
| 静态方块能力 | `definitions/blocks/<ns>/<path>.block.json` | `sc_packloader::block` 组件表 -> `sc_block` 致密列 |
| 物品能力 | 行为包物品 JSON（`minecraft:item`） | `sc_packloader::item` 中的 `ItemComponents` -> 运行时物品注册表 |
| 合成/熔炉配方 | 行为包配方 JSON | `sc_recipe` / 运行时配方快照 |
| 方块掉落物 | 版本包战利品表 + `minecraft:loot` 引用 | 编译进 drops 列，由确定性掷骰消费 |
| 世界生成 | 生成器数据与描述符 | `sc_worldgen` 三层架构（Base / Structure / Decoration） |

原则始终一致：**在数据中声明，在编译期校验，在系统中读取快照**。不要在游戏逻辑代码中针对具体标识符做分支判断。

#### 代码风格

**命名与结构**

- 类型使用 `UpperCamelCase`，函数/变量使用 `snake_case`，常量使用 `SCREAMING_SNAKE_CASE`。
- 每个文件聚焦单一主题；超过约 800 行时，考虑拆分为模块目录（`mod.rs` + 子模块）。
- 保持公开 API 精简：能用 `pub(crate)` 时优先于 `pub`。
- 不要用 `Box<dyn Trait>` 模拟类继承，请使用组件组合与数据表。

**文档注释**

遵循所在模块的文档注释风格。现有大部分公开条目使用**双语** `///` 注释（中文在前，英文在后）。新模块可使用纯英文注释，但请勿仅为了统一语言而重写现有注释。

```rust
/// 将秒数转换为挖掘 tick（向上取整，至少 1 tick）。
///
/// - `seconds`: 持续时间（秒）
pub fn ticks_from_seconds_ceil(seconds: f32) -> i32 { /* ... */ }
```

注释应解释**为什么**以及**契约**（边界、失败语义、所有权），不要复述代码本身。

**错误处理**

- 库代码返回 `Result`，错误类型应携带**上下文**：包名、文件路径、字段路径、世界/区块/操作 ID。
- 绝不将“数据损坏 / 未知格式”降级为空气、默认值或 `Ok(())`。
- 热路径避免使用 `unwrap()`/`expect()`；启动与不变量检查可在附带清晰信息的前提下使用。
- 跨 crate 错误码请使用 `sc_error` 派生宏（`#[derive(ScError)]` + `#[sc_error(code = "...")]`）。

**日志**

- 使用 `log` + `sc_log::t_log!`（本地化键），不要使用 `println!`。
- 切勿打印 token、密钥、鉴权载荷或完整的玩家隐私数据。
- 高频路径不要每 tick 打日志，请使用计数器或采样。

**`unsafe`**

工作区允许 `unsafe`，但每一个 `unsafe` 块都必须：

1. 附带 `// SAFETY:` 注释说明前置条件。
2. 不得用于绕过所有权模型（尤其是跨 Region 写入或跨 `await` 持锁）。
3. 封装在尽可能小的模块中，并对外提供安全的公开 API。

#### 并发与所有权红线

完整规则请参阅 [`AGENTS.md`](AGENTS.md)。最常见的陷阱如下：

1. **同一时刻一个对象只有一个权威所有者**（区块、实体、背包、连接）。
2. **工作线程只准备结果；所有者负责发布。** 过期结果按 epoch/实例身份丢弃。
3. **跨 Region 传递值，绝不传递共享可变引用。** 队列必须有界并在满载时返回 `Busy`。
4. **ECS 锁只提供内存安全，不代表业务写入权限。**
5. **不要跨 `await` 持有 `Res`/`ResMut`/组件/区块/缓存守卫。** 请先提取拥有所有权的快照。
6. **切勿在同一系统中既读取 `Events<E>` 又调用 `send_event::<E>`**（同资源读写会导致死锁）。
7. **ECS Events 不是可靠队列。** 关键事实必须经过带终态回执的显式有界队列。
8. **禁止无界 `spawn`。** 任务必须可注册、可取消、可排空，并绑定到连接/世界/运行时生命周期。

#### 测试要求

**最低标准**

- 新逻辑需要单元测试；Bug 修复需要能复现该 Bug 的回归测试。
- 解析/编译改动：覆盖**合法、缺失字段、未知字段、越界、重复、冲突**场景。
- 协议改动：Golden 字节往返测试及边界情况（截断、无效 varint、未知数据包）。
- 确定性逻辑：固定输入 -> 固定输出；绝不依赖迭代顺序。

**测试存放位置**

- 单元测试：与被测代码同文件的 `#[cfg(test)] mod tests`。
- 跨模块/真实数据测试：crate 下的 `tests/` 目录或显式的 `*_tests.rs`（例如真实版本包端到端测试）。
- 依赖真实数据的测试必须支持跳过（`#[ignore]` 或在数据缺失时显式跳过），不要让其他人的默认环境直接失败。

**性能改动**

性能优化 PR 必须包含：

1. **输出不变的证明**：固定种子或固定输入的摘要/哈希在改动前后完全一致。
2. **可复现的基准测试**：硬件环境、构建配置（release）、线程数、样本量以及指标（CPS、p50/p95/p99、RSS）。
3. **算法未变的声明**：随机数消费顺序、f32 位模式及结构放置顺序不得在优化过程中被“顺便清理”。

> 没有测量数据的“优化”将被视为重构，需要单独评审。

**单元测试无法证明的内容**

以下主张**不能**仅靠单元测试或“我本地跑过”来支撑，请勿在 PR 中如此声称：

- 真实客户端能完成登录/区块/传送/hook 取消流程（需要真实 Bedrock 客户端）。
- 掉电或崩溃后的恢复能力（需要真实磁盘与故障注入）。
- 高并发下的稳定性（需要压测与多玩家场景）。
- 具体的内存/吞吐量数字（需要固定硬件与 RSS/分配器基线）。

单元测试只能证明**在测试替身下，逻辑对给定输入满足其契约**。请精确陈述您证据的边界。

#### 版本包与联动重编

这是本项目最容易踩坑的失败模式：

- 动态插件（`.scplugin` / `.so` / `.dll`）与宿主共享 `sc_ecs` 资源身份。**资源 ID 由类型布局推导**：在跨 DLL 可见的资源上增删字段会改变内存布局，导致旧插件无法再找到该资源。
- 因此：**任何对跨 DLL 可见类型布局的修改，都必须同步重编版本包中的全部 Rust 插件**，且 PR 中必须注明“需要重编版本包插件”。
- C-ABI 函数表（`sc_plugin_api`）是独立的契约：增删函数指针需要升级版本号或进行能力协商，不得静默修改 V1 布局。

### 改进文档

文档是代码库的一部分，与代码同等标准评审。

- 修复过时的 README 说明、失效链接、旧命令以及错误的版本包指引。
- 当公开条目的契约不清晰时，完善文档注释：补充边界、失败语义、所有权与单位。
- 将模糊的错误信息替换为可操作的提示（版本包、文件、字段、冲突点）。
- 不要为已有设计文档的功能另起一份平行文档，请直接更新现有的唯一事实来源。
- 除非正在编辑本身已采用双语注释的模块，否则代码注释请保持英文。

如果不确定某项改动该放在哪里，在编写长篇文档前请先在开发交流 QQ 群（**1138993589**）或通过邮件 **<youzikua@gmail.com>** 咨询。

### 生成式 AI 政策

**允许并鼓励 AI 辅助贡献**

您可以使用**生成式 AI 工具**（LLM、编程 Agent、代码补全引擎、聊天助手）来辅助编写代码、测试、文档、数据转换脚本与重构。本项目明确对 AI 友好。使用这些工具**不是**低质量的标志；**未加审查就提交其输出才是**。

**不可妥协的要求**

1. **您是第一责任作者。** 您必须能够解释代码做了什么、为何如此组织、开销如何以及失败模式是什么。“是模型写的”不是有效回答。
2. **对照仓库核实每一个符号。** 每个 API、类型、字段、配置键、数据包 ID 和 NBT 键都必须真实存在于代码库中。模型会产生幻觉，编译器与测试才是权威。
3. **遵守架构约束。** `AGENTS.md` 规则 1–12、数据驱动管线、ECS 组合、宏作为单一事实来源、Region 所有权以及有界队列均非可选项。无视这些规则的代码即使能编译也会被拒绝。
4. **亲自运行检查。** `cargo check`、定向 `cargo test`、`clippy` 与 `fmt`，并在 PR 中报告确切命令与结果。“模型说它能跑”不是证据。
5. **如实披露实质性辅助。** 在 PR 中注明所使用的**模型**与**工具**以及辅助范围（例如：“模型：GPT 6.2 Astra；工具：Codex —— 起草了解析器，随后手动重写了错误处理与测试”）。披露是为了给评审者提供上下文，而非惩罚您。
6. **尊重许可证与隐私。** 不要从未知或不兼容来源粘贴代码；不要将 token、密钥、玩家数据或隐私日志发送给外部模型。
7. **保持 diff 小巧且易于评审。** 不要一次性丢出上千行的生成式重写。每个 PR 只做一件逻辑变更。

**禁止纯“Vibe Coding”**

此处的“Vibe coding”指**未经过逐行阅读、编译、测试或架构审查**就直接提交生成输出。以下行为明确不可接受：

- 提交自己未逐行阅读过的代码。
- 把“能编译”当作唯一验证标准。
- 接受仓库中不存在的虚构 API。
- 让模型凭空捏造协议布局、NBT 键、LevelDB 键或配置字段。
- 删除测试、弱化断言、吞掉错误或绕过所有者检查的生成式“修复”。
- 批量生成低质量 PR 或 Issue，将审查负担转嫁给维护者。
- 未阅读现有约束与兼容性要求，就用 AI 来争论设计决策。

维护者可能会直接关闭低投入的生成式 PR 而不做详细评审。这不是针对工具本身的判断，而是针对未经审查输出的判断。

**披露模板**

```markdown
## AI 辅助说明
- 模型：<模型名称 / 版本，例如 GPT 6.2 Astra>
- 工具：<工具名称 / 版本，例如 Codex>
- 范围：<涉及文件或模块>
- 人工审查：<您重写、核实或拒绝了哪些内容>
- 验证：<实际运行的命令与结果>
```

**正反示例**

| 可接受 | 不可接受 |
| :--- | :--- |
| Agent 起草了新的致密列及测试；您逐行阅读、修复了宏接线并跑通测试套件。 | 直接粘贴调用不存在 API（如 `world.get_column_mut`）的生成模块且未编译。 |
| 模型将设计笔记拆解为检查清单；您逐步实现并逐一核实 API。 | 凭空猜测字段顺序且无 Golden 夹具的生成式协议编解码器。 |
| 根据 schema 生成重复的 match 分支，并检查穷尽性。 | 因为“模型说测试写错了”而直接删掉失败的测试。 |
| 用 AI 解释不熟悉的模块，随后对照源码确认。 | 一天之内批量开启二十个生成式 PR。 |

标准很简单：**AI 可以加速工作，但不能替代理解、验证与所有权意识。**

---

## 代码与提交规范

### 提交信息（Commit Messages）

- 从 `main` 分支切出：`feat/xxx`、`fix/xxx`、`refactor/xxx`、`chore/xxx`。
- 一个 PR 只做一件事，不要把格式化、重命名与逻辑改动混在同一次提交中。
- 推荐使用 Conventional Commits；英文或中文摘要均可：

```text
feat(block): add the sc:glow_aura component and dense column
fix(fluid): fix expectation validation for dual-layer waterlogged writes
refactor(worldgen): collapse Y-independent cache keys to (x, z)
test(packloader): add rejection cases for duplicate JSON keys
```

- 不要对已推送的公共分支执行 `--amend`，也不要强推（force-push）他人的分支。

### Pull Requests

**PR 模板**

```markdown
## 改动动机
（为什么需要这项改动；关联的 Issue）

## 改动内容
（按 crate/文件列出；说明行为变化与兼容性影响）

## 验证情况
- [ ] cargo check -p <crate> -j 1
- [ ] cargo test -p <crate> --lib（结果：xx passed）
- [ ] 新增/更新的测试：<测试名称>
- [ ] 性能改动：改动前后数据与输出摘要

## 风险与回滚
（存档/协议/插件 ABI 影响；如何回滚）
```

**提交前检查清单**

- [ ] 未提交任何运行时数据（`target/`、`logs`、`worlds`、`.scver`、`*.scplugin`）。
- [ ] 不包含 token、密钥或玩家隐私数据。
- [ ] 新增公开条目均已编写文档注释。
- [ ] 所有“必须保持同步”的列表均由宏或编译期断言生成。
- [ ] 失败路径均显式处理，无静默回退。
- [ ] 无跨 `await` 持锁，无无界队列或无界任务。
- [ ] 每个受影响的 crate 均可独立通过 `cargo check`。
- [ ] 如存在实质性 AI 辅助，已按[生成式 AI 政策](#生成式-ai-政策)披露。

**评审流程**

1. 维护者会在合理时间内给出第一轮反馈；架构层面的分歧请转移至 Issue 讨论。
2. 评审优先级：**正确性 > 兼容性 > 可维护性 > 代码风格**。
3. 作者需回应每一条评审意见：修改它、解释它，或明确说明不采纳的理由。
4. 合并需要至少一位维护者批准、本地/CI 验证通过，且无未解决的阻塞性意见。
5. 维护者可能会直接向您的分支推送小幅修正（如拼写、格式）；较大修改会先与您沟通。

---

## 加入项目团队

我们欢迎愿意承担长期角色的贡献者——包括 Issue 分诊、代码评审、子系统维护、版本包维护或文档编写。

这里没有正式的申请表，通常的路径是：

1. 提交并落地几个聚焦且测试充分的贡献。
2. 以证据和尊重的态度参与 Issue 讨论与代码评审。
3. 如果您希望负责某个模块，欢迎在开发交流 QQ 群（**1138993589**）或通过邮件 **<youzikua@gmail.com>** 联系。

维护者更看重可靠性、架构判断力与持续跟进，而非单纯的提交数量。长期提交未经审查的生成式 PR 并不是加入团队的路径。

---

## 常见问题（FAQ）

**Q：我的方块 JSON 加载失败，但字段看起来都对。**  
A：请检查：路径是否与 identifier 一致；`description.states` 是否为完整的笛卡尔积；`sc:protocol_runtime_ids` 数量是否与状态总数完全相等；是否存在重复的 JSON 键；是否使用了已移除的字段。错误信息中会包含具体文件与字段路径。

**Q：为什么不能在系统里直接调用 `chunk.set_block(...)`？**  
A：这会绕过所有者校验、内容版本号、脏标记跟踪以及事实发布流程。请使用 `BlockChangeQueue`。

**Q：我的系统跑在根 `Update` 里，但评审者说放错位置了。**  
A：根 `Update` 仅用于全服控制面。游戏逻辑 tick 属于 `SCGameTick`，未来将按 Region 并行驱动。

**Q：为什么测试里 `Query` 的遍历顺序不稳定？**  
A：`Query` 的实体顺序是不确定的。需要确定性时请手动排序或使用显式索引，切勿依赖迭代顺序。

**Q：我能直接修改 `Cargo.toml` 的 resolver 或升级主版本依赖吗？**  
A：请先开 Issue 讨论。resolver 与依赖图会影响整个工作区构建，需要单独评审与回归测试。

**Q：性能优化真的必须附带基准测试吗？**  
A：是的。没有固定环境基准测试和输出一致性证明的性能改动，无法被评审，也无法防止后续性能回退。

**Q：我可以用 AI 来编写这次贡献吗？**  
A：可以，并且我们鼓励这样做。但您必须逐行阅读、核实、编译、测试并能为每一行代码负责。严禁纯 vibe coding——即未经理解与验证就提交生成输出。详见[生成式 AI 政策](#生成式-ai-政策)。

**Q：我在哪里可以提问或参与开发讨论？**  
A：欢迎加入开发交流 QQ 群 **1138993589**，或发送邮件至 **<youzikua@gmail.com>**。涉及敏感安全问题请仅使用邮件。

---

<!-- omit in toc -->
## 致谢与来源

本指南基于 **contributing-gen** 模板（[Make your own](https://github.com/bttger/contributing-gen)），并结合 SculkBedrock 的架构规范、验证纪律与生成式 AI 政策进行了适配。行为准则改编自 [Contributor Covenant](https://www.contributor-covenant.org/) 2.1。

再次感谢您的贡献！把事情做对远比单纯做快更重要；当两者兼得时，这个项目就会变得真正好用。
