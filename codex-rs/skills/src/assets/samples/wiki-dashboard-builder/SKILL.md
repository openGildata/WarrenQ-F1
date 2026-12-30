---
name: wiki-dashboard-builder
description: |
  从 Wiki 知识库创建可定时自动刷新的多维 HTML 看板。支持任意主题（个股/行业/概念/宏观等）。
  适用场景：(1) 用户要求基于已有 Wiki 生成看板/仪表盘；(2) 用户需要 HTML 看板具备自动更新能力；
  (3) 用户要求配置定时刷新任务；(4) 用户已有研究 Wiki 需要可视化呈现。
  触发词：wiki看板、自动更新看板、dashboard、仪表盘、定时刷新、看板自动更新、HTML看板。
metadata:
  openclaw:
    tags: [wiki dashboard]
    category: research
---

# Wiki Dashboard Builder

从 Wiki 知识库生成可定时刷新的多维 HTML 看板，三阶段工作流（Phase 1 为必做，Phase 2/3 按需）。

> ⚠️ **作用域声明**：本技能中**所有** HTML 生成规范（布局、样式、数据锚点、格式约束、Chart.js 写法等）**仅适用于 Wiki 看板**这一种输出形态。它们不是通用 HTML 生成规范，不应在任何非看板 HTML 场景中引用或执行。生成普通报告页、图表页、或其他非看板 HTML 时，忽略本文档的全部 HTML 规则。

### 用户视角

用户只需关注两件事：**输入 → Wiki 知识库**，**输出 → 看板 HTML**。

**不主动暴露**（内部文件）：
- Schema JSON、Extractor/Renderer/Updater 脚本路径

**必须告知用户**（用户配置）：
- Cron 任务名称、执行频率、下次运行时间
- 是否开启执行完成通知
- 如何手动触发或暂停（不说 cron job ID，说「告诉我"暂停刷新"就行」）

---

## 架构概览

```
Wiki (.md 文件集合)
    │
    ▼
┌──────────────────┐
│ ① JSON 数据层     │ ← 单一事实来源（静态数据）
│ dashboard.json   │
└──────┬───────┬───┘
       │       │
       ▼       ▼
┌──────────┐ ┌──────────────┐
│② Renderer│ │③ Data Updater│ ← 两个消费者，互不干扰
│JSON→HTML │ │ API→动态数值  │
└────┬─────┘ └──────┬───────┘
     │               │
     └───────┬───────┘
             ▼
      看板 HTML
```

- **JSON** 是静态数据的唯一真相源
- **Renderer** 全量重写静态区块，动态字段写占位值
- **Updater** 盲匹配替换动态字段——不关心当前值是什么

---

## Phase 1 · 从 Wiki 生成看板（含 JSON Schema 设计）

> **Schema 先行原则**：JSON Schema 在生成 HTML 之前设计好，无论用户是否要求自动更新都**必须完成**。
> 后续用户要求自动更新时，直接复用已有 Schema，无需逆向解析 HTML。

### 1.1 发现 Wiki 结构

**不预设维度表。** 从 Wiki 目录和内容中动态发现该主题的实际信息架构。

步骤：
1. **读目录/索引文件**（如 `目录.md`、`index.md`）→ 了解 Wiki 组织方式
2. **扫描一级子目录名**（如 `事件/`、`观点/`、`数据/`）→ 初步判断数据维度
3. **抽样读 3-5 个代表性文件** → 确认实际数据形态

提取时有几类通用模式（按 Wiki 实际有则提取，无则跳过）：

| 你看到什么 | 提取为什么 |
|-----------|-----------|
| 任何形式的"概览/摘要/定义"文件 | `header.summary` + `tags` |
| 数值型指标（绝对值/比率/增速） | `kpi[]` 卡片 |
| 时间序列数据（年/季/月度） | `body_blocks[趋势图]` |
| 分组/分类 数据（市场份额、行业结构） | `body_blocks[分组对比]` |
| "原因/逻辑/论证"型文字分析 | `opinions[]` 或 `body_blocks[分析]` |
| 带日期的记事/里程碑/新闻条目 | `events[]` 时间线 |
| 警告/不确定性/障碍相关描述 | `risks[]` 风险矩阵 |
| 外部数据源/机构统计/报告引用 | `references` |

**核心原则：Wiki 里有什么就提取什么，Wiki 里没有的不要编。**

### 1.2 确认主题类型

提取数据后，判断主题类型（影响后续区块设计）：

| 类型 | 典型特征 | 看板重点 |
|------|---------|---------|
| **个股/公司** | 有 ticker + 财报数据 + 同业对比 | KPI·估值·事件·观点 |
| **行业** | 多家公司 + 行业总量 + 政策驱动 | 集中度·规模趋势·政策催化 |
| **概念/主题** | 跨行业 + 催化事件 + 映射标的 | 概念图谱·受益标的·时间线 |
| **宏观** | 经济指标 + 政策面 + 跨期对比 | 指标趋势·周期定位·预测区间 |
| **基金/产品** | 净值 + 持仓 + 业绩归因 | 业绩·风险指标·持仓透视 |

### 1.3 设计 JSON Schema（与用户确认后写入）

**这是 Phase 1 的强制性产出物**，无论用户是否要求自动更新。它既是当前 HTML 的数据契约，也是未来自动更新脚本的接口。

#### 1.3.1 与用户确认结构

基于 1.1 提取的内容，与用户确认：

1. **区块清单**："我从 Wiki 中识别到以下数据维度：[列表]。哪些需要放进看板？"
2. **动态字段标注**："以下指标会每日变化，需要标注为动态字段：[列表]。确认？"
3. **图表类型**："以下维度适合可视化：[列表]。每个用什么图表？"
4. **配色风格**："看板配色偏好？默认深色金融风，也可以选浅色商务风。"

#### 1.3.2 写入 Schema

确认后，将 schema 作为 JSON 文件写入 `files/data/{topic}_dashboard.json`。参考 `references/json-schema-template.md`。

Schema 必须包含：
- 每个字段的类型、来源、更新触发条件
- 动态字段标注 `dynamic: true`
- `_dynamic_fields` 数组（列出所有动态字段的路径，供 Renderer 和 Updater 共用）
- `_as_of` 字段记录 Wiki 提取时间

#### 1.3.3 Schema 设计示例

以个股为例，`_dynamic_fields` 可能是：
```json
"_dynamic_fields": [
  "header.tags[市值]",
  "kpi[PE(TTM)].value",
  "kpi[一致预期目标价].sub",
  "body_blocks[consensus].insight_text",
  "body_blocks[peers].chart_data.catl"
]
```

以宏观为例（通常无动态字段）：
```json
"_dynamic_fields": []
```

### 1.4 按 Schema 导出完整 JSON 数据

将 1.1 提取的结构化数据按 1.3 定义的 schema 填入所有字段。此时 JSON 文件从"schema 骨架"变为"完整数据文件"。

**关键原则**：
- 所有数字带单位、时间戳、口径
- 数组字段支持变长（事件、观点、标签可增删）
- **字段名从 Wiki 实际内容派生，不套用公司模板的字段名**

### 1.5 按 JSON 生成 HTML 看板

#### 1.5.1 设计看板布局

检查 1.3.1 是否已确认配色风格：
- **已确认** → 直接执行，无需再次确认
- **未确认**（用户跳过或遗漏）→ 补充确认："看板配色偏好？默认深色金融风，也可以选浅色商务风。"

#### 1.5.2 生成看板 HTML

> 以下要求**专属于 Wiki 看板 HTML**，不适用于其他场景生成 HTML。

一次性生成完整看板 HTML（CSS + JS 内联，不依赖外部 CDN）。要求：

- Chart.js 的资源引用必须放在`<head></head>`标签内
- Chart.js 内联（`<script>` 标签直接写 chart.js 代码）
- 响应式网格布局（CSS Grid，12 列）
- 金融风格配色（暗底 or 浅底，统一的 CSS 变量）
- 所有数据值可被正则定位（结构一致、格式固定）
- **动态字段使用 JSON 中的当前值写入**——不写 `{{MARKER}}`，不写 `TODO`，写真实旧值（后续 Updater 会刷新）

#### 1.5.3 主动询问自动更新

HTML 生成完毕后，**必须**主动询问用户：

> 「看板已生成。需要配置自动更新吗？这样 Wiki 内容变更或行情数据刷新时，看板会自动同步。如果暂时不需要，后续也可以随时补配。」

- 用户同意 → 直接进入 Phase 2
- 用户拒绝 → 记录跳过，结束 Phase 1
- 用户犹豫 → 说明一次配置後不再需要手动操作，降低心理负担

**不向用户暴露内部文件路径**。Schema JSON、更新脚本、commit 记录等是 agent 的工作文件，用户只需知道「看板在哪里」和「是否自动更新」。除非用户主动询问，否则只告知看板 HTML 的路径。

---

## Phase 2 · 创建自动更新脚本（按需）

> **前置条件**：Phase 1 已完成，`dashboard.json` 已存在且包含 `_dynamic_fields`。

三种更新脚本，由用户决定实现哪些：

### 2.1 Wiki Extractor（Wiki → JSON）

**何时需要**：用户会持续更新 Wiki 内容。如果 Wiki 是静态的一次性产物，可跳过。

**脚本**：参考 `references/extractor-prompt-template.md`

核心逻辑：
1. 遍历 Wiki 目录，比较文件修改时间与 JSON `_as_of` 日期
2. 新文件/修改文件 → 提取结构化信息 → 映射到 JSON 对应字段
3. 写回 JSON（增量更新，不重写全量）
4. 输出变更摘要

#### 2.1.1 处理未映射的 Wiki 内容（Schema 演化）

当 Wiki 新增了 JSON 中没有对应字段的内容，按以下规则处理：

| 新增内容形态 | 处理方式 | 示例 |
|------------|---------|------|
| 数组类内容（新事件、新观点、新风险） | **自动扩展**：在 JSON 对应数组尾部追加 | Wiki 加了一个事件页 → `events[]` 追加 |
| 指标类内容（新 KPI 卡片、新数据序列） | **自动扩展**：在 `kpi[]` 尾部追加 | Wiki 加了"市占率"数据 → JSON `kpi[]` 加一条 |
| 结构性内容（全新分析维度，需新建 body_block） | **暂停并询问用户**：报告发现 + 建议如何整合 | Wiki 新建了"对比分析/"目录 → 确认后新增 schema 字段 |
| 内容无法确定归属 | **暂停并询问用户**：展示摘要，让用户决定 | 独立分析文档，不是典型格式 |

### 2.2 HTML Renderer（JSON → HTML）

**何时需要**：配置了 Wiki Extractor（JSON 会变更），或用户手动修改了 JSON。如果 JSON 永不变化，可跳过。

**脚本**：参考 `references/renderer-prompt-template.md`

核心约束：
- **全量重写** HTML（用 `write`）
- 动态字段写入 JSON 中的旧值作为**占位**（Renderer 不负责取实时数据）
- 保持 HTML 结构完全一致——尤其是 Chart JS 数据行、动态字段引用格式
- 读取 JSON 的 `_dynamic_fields` 确定哪些位置写占位值
- 渲染后验证：无 `{{` 残留、关键格式未变

### 2.3 Data Updater（API → 动态字段）

**何时需要**：JSON 的 `_dynamic_fields` 非空（即看板包含动态数据）。如果所有字段都是静态的（如纯宏观看板），可跳过。

**脚本**：参考 `references/updater-prompt-template.md`

核心约束：
- 用 `edit` 精准替换，不重写整个文件
- 正则盲匹配——不依赖当前具体数值
- 不改变 HTML 结构，只替换数值
- 读取 JSON 的 `_dynamic_fields` 确定需要刷新哪些位置

---

## Phase 3 · 配置定时任务（按需）

> **前置条件**：Phase 2 中至少实现了 Data Updater。

### 3.1 确定刷新频率

与用户确认：

| 场景 | 建议频率 |
|------|---------|
| 收盘后看板（个股/行业） | 每日 17:00-17:30 |
| 盘中实时（个股） | 每 30 分钟 |
| 宏观看板（数据发布日） | 每月 15 日 |
| 静态看板 | 不需要定时 |

### 3.2 创建 Cron Job

参考 `references/cron-setup-guide.md`，用 MCP `cron_create` 工具创建 job（没有 shell 里的 `cron` CLI，不要执行 `cron run/list/...`；多工作区不确定 `cwd` 时先调 `cron_workspaces` 确认）：

- `schedule.kind` = `"cron"`
- `sessionTarget` = `"isolated"`
- `payload.kind` = `"agentTurn"`
- `timeoutSeconds` = 1800
- 三步串行：Extractor（如已实现）→ Renderer（条件执行）→ Updater（必执行）

> **如果只有 Updater 没有 Extractor/Renderer**（纯行情刷新场景），Agent Prompt 只包含 Updater 步骤。

### 3.3 首次手动触发验证

用 MCP `cron_run_now`（`{"id": "<jobId>"}`）手动触发一次，验证通过後再交予自动调度。

---

## 参考文件

| 文件 | 内容 | 何时读取 |
|------|------|---------|
| `references/json-schema-template.md` | Dashboard JSON 通用 schema 模板 | Phase 1.3 设计 Schema 时 |
| `references/extractor-prompt-template.md` | Wiki→JSON 提取器 Agent Prompt 模板 | Phase 2.1 编写 Extractor 时 |
| `references/renderer-prompt-template.md` | JSON→HTML 渲染器 Agent Prompt 模板 | Phase 2.2 编写 Renderer 时 |
| `references/updater-prompt-template.md` | 行情/数据刷新器 Agent Prompt 模板 | Phase 2.3 编写 Updater 时 |
| `references/cron-setup-guide.md` | Cron 定时任务配置指南 | Phase 3 配置定时刷新时 |
| `references/dynamic-static-coexistence.md` | 动态/静态配合约束详细规则 | 编写 Renderer 或 Updater 时 |

---

## 重要提醒

0. **HTML 规范作用域**：本文档中的一切 HTML 规则（布局/样式/正则锚点/格式约束）**仅在 Wiki 看板场景下生效**。其他场景生成 HTML 时不得受其影响。
1. **Schema 先行 · 永不跳过**：无论用户是否要求自动更新，Phase 1.3 必须完成。它是后续一切的接口。
2. **主动询问自动更新**：Phase 1 完成后必须问用户，不做默认静默。
3. **用户只需关注看板**：不暴露内部文件路径。但 cron 任务名、频率、通知状态必须告知用户。
4. **JSON 即真相**：HTML 的一切静态内容最终来自 JSON，不做"推理填充"
5. **Renderer 後必跟 Updater**：Renderer 写入的旧动态值不可信，必须用 Updater 刷新
6. **正则兼容性优先**：HTML 结构和数据格式的设计要以 Updater 正则能稳定匹配为前提
7. **`_dynamic_fields` 是共用契约**：Renderer 用它决定写占位，Updater 用它决定刷新哪些位置
8. **Wiki 无变更则跳过 Renderer**：节省执行时间
9. **首次完整链路必须手动测试**：不要直接信任 cron
