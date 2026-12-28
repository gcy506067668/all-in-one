# AIO 功能待办

## 进行中 / `v1.0.2`

- [x] **To-Do 需求池 & 普通会话默认挂载 `todo_*` MCP 工具**：顶栏轻抽屉随时唤出（`Ctrl+Shift+T` / `⌘⇧T`），普通会话默认通过内置鉴权 MCP 挂载 `aio_todo_add / aio_todo_list / aio_todo_update`（可在「设置 → 智能体」开关），支持对话自动录入、手动编辑筛选与一键开启实现会话。
- [ ] **日常小问题与细节打磨**（随 `v1.0.2` 一并收口）。

## 规划中 / `v1.0.3`（AI 研发流水线闭环）

- [ ] **文件化角色体系（`SOUL.md` + 可选 `MEMORY.md`）**：YAML Frontmatter + Markdown 正文，支持全局与项目级 `.aio/roles/` 覆盖、内置 4 标准角色（需求分析 / 工程开发 / 测试验证 / 代码评审）并兼容导入 `.claude/agents/*.md`。
- [ ] **会话级迭代编排（会话 = 迭代）**：主会话作为 Orchestrator 调度角色团队，单迭代内按角色固定常驻子会话、支持「轻量会话 ⇄ 编排迭代」双向无缝切换、每阶段可配「自动推进 / 人工确认」闸门与有限打回、零侵入迭代产物目录与右侧检查器「迭代」Tab。
- [ ] **配套体验与跨机同步前置**：阶段暂停 / 审批冒泡桌面提醒与角标、GitHub Release 应用内版本更新检查、项目 `git_remote_url` 预埋与标准备份导出/导入。

## 已在 `v1.0.1` 完成

- [x] **双主题视觉与 7 档语义排版升级**：Vibrancy Obsidian × Neutral Alabaster 护眼浅色主题、统一浮层/表单/弹窗原语与右侧 AI 分栏体系。
- [x] **实时资源监控**：主机库内置远端 Linux 服务器实时监控面板（CPU / 内存 / 磁盘 / 网络 / Top 进程 / NVIDIA GPU / 华为昇腾 NPU），以及顶栏本机负载实时弹层。
- [x] **SQL 结果提取与交互升级**：引擎专属图标、三级联菜单、多行框选 `Ctrl+C` 多格式提取（TSV / CSV / SQL Inserts / Updates / WHERE）与异步导出。
- [x] **首次引导与 macOS 文字渲染修复**：启用 `gpui_platform/font-kit`、首次访问引导页与后台浏览器登录、登录 Shell 探测防误报及安装管道 `pipefail` 加固。

## 已在 `v1.0.0` 完成

- [x] **SQL & Redis 数据库工作台**：支持 MySQL、PostgreSQL、TiDB、ClickHouse、SQLite 与 Redis（单机/集群），内置结果集虚拟滚动、DDL 查看与生产写操作二次确认。

## 后续远期规划（`v1.1+` / 未排期）

- [ ] **跨机数据同步（Windows ↔ Mac）与工作区 WIP 快照挂起/恢复**（Git 私有库 / WebDAV / S3 / 轻量自托管）。
- [ ] **团队跨机沟通与会话只读进度共享**。
- [ ] 在当前 SSH 终端内嵌**服务器实时监控停靠面板**（可与底部/右侧 SFTP 同时显示或切换）。
- [ ] 支持**多主机批量执行与广播输入**，向选定的主机批量发送命令或同步终端输入。
- [ ] 在 SSH 工作区查看和管理远端 **Docker 容器**。
- [ ] macOS Apple Developer ID 签名与公证、Windows Authenticode 代码签名自动化。
