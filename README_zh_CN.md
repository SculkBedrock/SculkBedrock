<div align="center">
  <a href="https://github.com/SculkBedrock/SculkBedrock">
    <img src="repo_banner.svg" alt="SculkBedrock">
  </a>

  <h3>用 Rust 编写的下一代 Minecraft: Bedrock Edition 服务端软件</h3>

  [![English](https://img.shields.io/badge/English-1e293b?style=for-the-badge)](README.md)
  [![简体中文](https://img.shields.io/badge/简体中文-2769da?style=for-the-badge)](README_zh_CN.md)

  <p>
    <a href="https://feedback.minecraft.net/hc/en-us/sections/360001186971-Release-Changelogs">
      <img src="https://img.shields.io/badge/Minecraft-v26.40_(Bedrock)-2ea44f?style=flat-square" alt="Minecraft">
    </a>
    <a href="https://www.rust-lang.org/zh-CN/">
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
    <a href="#-反馈与联系">
      <img src="https://img.shields.io/badge/QQ%E7%BE%A4-1138993589-12B7F5?style=flat-square&logo=tencent-qq&logoColor=white" alt="QQ 群">
    </a>
    <a href="https://app.codacy.com/gh/SculkBedrock/SculkBedrock/dashboard?utm_source=gh&utm_medium=referral&utm_content=&utm_campaign=Badge_grade">
      <img src="https://app.codacy.com/project/badge/Grade/83187f62d59b4e8fa88455021ea2fe5a" alt="Codacy Badge">
    </a>
  </p>

  <p>
    <a href="#-简介">简介</a> •
    <a href="#-特性">特性</a> •
    <a href="#-开始使用">开始使用</a> •
    <a href="#-当前项目进度">项目进度</a> •
    <a href="#-特别鸣谢">特别鸣谢</a> •
    <a href="#-反馈与联系">反馈与联系</a>
  </p>
</div>

---

## 🎉 简介

**SculkBedrock** 是一个用 Rust 编写的 **Minecraft: Bedrock Edition** 第三方服务端软件。

围绕 **ECS 架构**、**数据驱动**、**热加载** 与 **超快区块生成系统** 构建，众多特性等你发现。

> [!IMPORTANT]
> **早期开发声明**
>
> 本项目处于非常早期的开发阶段，包含大量**未知 Bug** 与**许多尚未实现的功能**。目前没有正式发行版，**请不要在生产环境中使用**。
>
> 由于**项目开发时间跨度较大、作者自身水平问题及学业繁杂**，本项目可能有**部分架构设计 / 逻辑存在缺陷**，欢迎提交 PR 或 Issue 进行修正！

---

## 🎶 特性

| 特性模块                     | 核心亮点                                                                                                                                                                                                                  |
|:-----------------------------|:--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| **🧩 ECS 架构**              | 相比于传统服务端，**ECS 架构**更加贴合现代 MCBE 服务端的设计风格（尤其是 Mojang 开始大量使用 ECS 进行游戏开发）。在此基础上增加**异步 / 多线程**支持，充分发挥 CPU 性能。*（SC ECS 代码设计部分参考自 Bevy ECS 及 hecs）* |
| **📦 版本包**                | 无需重复下载多个版本的服务端，通过 `.scver` 版本包即可一键切换服务端游戏版本；数据随意修改，轻松自定义属于您的服务器。                                                                                                    |
| **🧱 数据驱动的方块 / 物品** | 兼容 MCBE 官方的**数据驱动**格式，另有单独设计的 **Block JSON** 格式等。                                                                                                                                                  |
| **🌿 原版特性支持**          | 尽可能地支持原版特性，实现近似原版的游戏体验。                                                                                                                                                                            |
| **⚡ 多线程区块管线**        | 超快的区块生成系统，生成速度可达 **741.3 CPS**。                                                                                                                                                                          |
| **🧵 多线程 / 异步支持**     | 原生支持**多线程 / 异步**，网络与游戏逻辑等通过调度器并发运行，保障游戏流畅度。                                                                                                                                           |
| **📡 基于意图的网络系统**    | 通过意图解耦游戏逻辑层与网络层，防止互相影响。                                                                                                                                                                            |
| **🔌 兼容 MCBE 官方 Addons** | 内置 **Molang 解释器与 JavaScript 解释器**，轻松运行 MCBE 官方 Addons；未来可能会进一步兼容 **《我的世界：中国版》** Python 插件。                                                                                        |
| **🛠️ 双轨插件系统**          | **Rust 内置插件**与 **C-ABI 动态库插件**共存，未来可能还会支持 **TypeScript 插件**等（根据实际情况而定，不保证实现）。                                                                                                    |
| **🖥️ 精美的 TUI 界面**       | 不知道有什么用，反正看着很牛逼就对了。                                                                                                                                                                                    |

> <sup>\* 目前区块生成系统尚未完善全部特性，待全部特性完善后速度会有所下降</sup><br>
> <sup>\* 此测试结果基于 Apple M6 芯片，不代表其极限生成速度</sup></br>
> <sup>\* 测试条件: 以 11线程 完整生成 317 Chunks</sup>

---

## 🎆 开始使用

### 前置条件

需要 **Cargo** 与 Rust 工具链来构建项目：[下载 Rust](https://www.rust-lang.org/zh-CN/learn/get-started)。

### 1. 获取版本包（必需）

服务端运行**需要版本包**，否则无法正常启动和进服。

1. 从 GitHub 的 [VersionPack](https://github.com/SculkBedrock/VersionPacks) 仓库获取，**或由服务端在启动时自动下载**。
2. 若手动下载，请将 `.scver` 文件放入 `version_packs/` 目录。
3. 版本包内的插件代码位于版本包仓库的 `crates/sc_vanilla` 下，您可以自行编译并打包至版本包 `plugins` 目录中，**也可直接从 GitHub Actions 获取预编译产物**。

### 2. 配置

- 常用配置位于 [`server_properties.toml`](server_properties.toml)（端口、MOTD、视距、每 tick 区块数、出生阈值）。

### 3. 构建与运行

> [!TIP]
> 您也可以直接从 **GitHub Actions** 的构建产物中获取**最新 SculkBedrock 版本**与**版本包内置插件**，无需手动从源码编译。

```shell
# 直接运行
cargo run -p sc_bootstrap
```

```shell
# 仅检查或编译
cargo check -p sc_bootstrap
cargo build -p sc_bootstrap
```

---

## ✅ 当前项目进度

<details open>
<summary><strong>🌐 网络</strong></summary>

- [x] 基础协议包实现
- [x] 登录与出生
- [x] 区块订阅 / 编码 / 有序交付循环与回执 *（部分完成，待评估）*
- [ ] ⏸️ **（正在进行 / 重磅功能 / 待评估）** 基于数据驱动和 ECS 的 ProtoBuf 网络协议格式
- [ ] 完整协议包实现

</details>

<details open>
<summary><strong>🎮 游戏逻辑</strong></summary>

- [x] 物品配方合成 *（部分完成）*
- [x] 实体摔落伤害计算 / 饱食度 *（部分完成）*
- [x] ⏸️ **（正在进行）** 工作台 / 熔炉 / 切石机等方块功能
- [x] ⏸️ **（正在进行）** 物品耐久度
- [x] ⏸️ **（正在进行）** 末影箱 / 箱子 / 发射器 / 投掷器等容器方块功能
- [ ] ⏸️ **（正在进行）** 掉落物碰撞
- [ ] 物品附魔 / 数值

</details>

<details open>
<summary><strong>🧱 方块与其他功能</strong></summary>

- [x] ⏸️ **（正在进行）** Block Entity 支持
- [ ] 功能方块
- [ ] ⏸️ **（正在进行）** 插件系统
- [ ] Molang 解释器

</details>

---

## 🙏 特别鸣谢

感谢以下开源项目在协议、存档、世界生成和服务端架构上的参考与启发 *（排名不分先后）*：

| 参考项目                                                                  | 开源许可证           | 备注                          |
|:--------------------------------------------------------------------------|:---------------------|:------------------------------|
| [CloudburstMC/Nukkit](https://github.com/CloudburstMC/Nukkit)             | `GPL-3.0`            | —                             |
| [PowerNukkit/PowerNukkit](https://github.com/PowerNukkit/PowerNukkit)     | `GPL-3.0`            | —                             |
| [PowerNukkitX/PowerNukkitX](https://github.com/PowerNukkitX/PowerNukkitX) | `LGPL-3.0`           | —                             |
| [pmmp/PocketMine-MP](https://github.com/pmmp/PocketMine-MP)               | `LGPL-3.0`           | —                             |
| [JSPrismarine/JSPrismarine](https://github.com/JSPrismarine/JSPrismarine) | `MPL-2.0` / `MIT`    | —                             |
| [NetrexMC](https://github.com/NetrexMC)                                   | `Apache-2.0`         | `rak-rs` & `binary-utils`     |
| [Pumpkin-MC/Pumpkin](https://github.com/Pumpkin-MC/Pumpkin)               | `GPL-3.0`            | 世界生成器（world generator） |
| [bevyengine/bevy](https://github.com/bevyengine/bevy)                     | `MIT` / `Apache-2.0` | —                             |

---

## 👉 反馈与联系

欢迎报告 Bug 或提出建议！提交 Issue 时请附带：

- 版本包身份与协议版本
- 相关日志与复现步骤

**联系方式与交流群：**

- 维护者邮箱：**<youzikua@gmail.com>**
- 开发交流 QQ 群：**1138993589**

> [!CAUTION]
> **切勿**将日志中的登录 token 粘贴到公开 Issue 或讨论中。

---

## 📄 许可证

如无特殊说明，项目内容以 **LGPL-3.0** 开源，详见 [`LICENSE`](LICENSE)。

## ⚖️ 免责声明

> **此项目与 Mojang AB、Microsoft 和网易公司并无关联，亦未对其游戏 / 软件进行任何反编译 / 破解等违法行为。所有代码均基于公开文档 / 开源项目实现。**
