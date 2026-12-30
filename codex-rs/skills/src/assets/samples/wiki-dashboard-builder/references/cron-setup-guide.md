# Cron 定时任务配置指南

> 使用 MCP 定时工具（`cron_create` / `cron_list` / `cron_get` / `cron_update` / `cron_delete` / `cron_runs` / `cron_run_now` / `cron_workspaces`）配置定时任务的完整指南。没有 shell 里的 `cron` CLI，不要执行 `cron run/list/remove/...`。

---

## 基本原则

| 原则 | 说明 |
|------|------|
| **独立 session** | 用 `sessionTarget: "isolated"`，不污染主会话 |
| **30 分钟超时** | 完整链路（Extractor + Renderer + Updater）预留 1800s |
| **串行执行** | 三个步骤在同一个 Agent Prompt 中按序执行 |
| **条件跳步** | Wiki 无变更时跳过 Renderer，节省时间 |

---

## Job 配置模板

```json
{
  "name": "{{TOPIC}}看板{{频率}}刷新",
  "description": "{{描述}}",
  "schedule": {
    "kind": "cron",
    "expr": "{{CRON_EXPR}}",
    "tz": "Asia/Shanghai"
  },
  "sessionTarget": "isolated",
  "payload": {
    "kind": "agentTurn",
    "message": "{{AGENT_PROMPT}}",
    "timeoutSeconds": 1800
  },
  "delivery": {
    "mode": "none"
  }
}
```

---

## 频率选择

### 单标的/公司看板

| 场景 | Cron | 理由 |
|------|------|------|
| 每日收盘后 | `30 17 * * 1-5` | 工作日收盘后更新 |
| 盘中每 30 分钟 | `*/30 9-15 * * 1-5` | 实时跟踪 |
| 每周 | `0 9 * * 1` | 长线跟踪 |

### 行业/概念看板

| 场景 | Cron | 理由 |
|------|------|------|
| 每日收盘后 | `30 17 * * 1-5` | 行业数据日频为主 |
| 每周 | `0 9 * * 1` | 周度行业研报更新 |

### 宏观看板

| 场景 | Cron | 理由 |
|------|------|------|
| 数据发布日 | `30 10 15 * *` | 每月 15 日（宏观数据发布窗口） |
| 每季度 | `0 9 1 1,4,7,10 *` | 季度 GDP 发布 |

---

## Agent Prompt 模板（串联三步）

```
执行 {{TOPIC}}多维看板{{频率}}刷新任务。按以下顺序执行：

## 第1步：Wiki → JSON（Extractor）
读取 {{EXTRACTOR_SCRIPT}} 了解详细规则。
检查 Wiki 目录 {{WIKI_PATH}} 是否有变更，如有则更新 {{JSON_PATH}}。
如无变更 → 输出「Wiki无变更，跳过Renderer」→ 直接进入第3步。

## 第2步：JSON → HTML（Renderer）
仅在第1步有 JSON 变更时执行。
读取 {{RENDERER_SCRIPT}} 了解详细规则。
用 write 全量重写 {{HTML_PATH}} 的静态区块。
严格遵守动态/静态配合约束。

## 第3步：行情刷新（Updater）
无论前两步是否有变更，必须执行。
读取 {{UPDATER_SCRIPT}} 了解详细规则。
调用 API 取最新数据，用 edit 精准替换动态字段。

## 完成后输出
- 各步骤状态（跳过/成功/失败）
- 变更摘要（如有）
- 当日快照（各动态字段的新旧值对照）
```

---

## 验证流程

### 首次验证

通过 MCP 工具执行，不要在 shell 里跑 `cron ...`：

```text
# 1. 手动触发一次：工具 cron_run_now，参数 {"id": "<jobId>"}

# 2. 检查 HTML 文件
确认动态字段已更新、静态内容完整

# 3. 如有问题，删除重建：工具 cron_delete，参数 {"id": "<jobId>"}
```

### 例行检查

- 每次 cron 执行输出摘要
- 如果有连续失败，用 MCP `cron_runs`（`{"id": "<jobId>"}`）查看历史
- 错误日志记录到 `memory/YYYY-MM-DD.md`

---

## 常用 MCP 工具

没有 shell `cron` CLI，以下均指 MCP 工具调用（参数为 JSON）：

| 操作 | MCP 工具 |
|------|------|
| 确认工作区（多工作区不确定 `cwd` 时先调） | `cron_workspaces` |
| 新建 job | `cron_create`（见上方 Job 配置模板） |
| 列出所有 job | `cron_list` |
| 查看 job 详情 | `cron_get` `{"id": "<jobId>"}` |
| 手动触发 | `cron_run_now` `{"id": "<jobId>"}` |
| 查看执行历史 | `cron_runs` `{"id": "<jobId>"}` |
| 暂停 | `cron_update` `{"id": "<jobId>", "enabled": false}` |
| 恢复 | `cron_update` `{"id": "<jobId>", "enabled": true}` |
| 删除 | `cron_delete` `{"id": "<jobId>"}` |