# SQLite 索引库 Schema 归档

> **归档对象**：派生索引库（默认 `~/.config/auto-memory/memory.db`，可用 `--index` 指定）。
>
> **权威来源**：`src/storage/schema.rs` 的 `DDL` 常量与 `SCHEMA_VERSION`。本文件是它的
> 可读快照；两者冲突时以代码为准。
>
> **归档时间**：2026-11-29，对应 `SCHEMA_VERSION = 3`。

字段说明同时写在 DDL 的 `--` 注释里。SQLite 没有 MySQL 的 `COMMENT` 子句，`--` 注释会随
建表语句保存在 `sqlite_master.sql` 中，`sqlite3 ... .schema` 可以直接看到。

---

## 1. 速览

- 连接参数：`PRAGMA foreign_keys = ON`、`journal_mode = WAL`、`busy_timeout = 10000`。
- 索引库是**纯派生数据**：删掉后 `reindex --full` 可从 vault 完整重建。
- 表分四类：

| 表 | 类型 | 用途 |
|---|---|---|
| `index_metadata` | 普通表 | 索引级键值：`schema_version`、`parser_version`、`last_indexed_at` |
| `project` | 普通表 | 已注册 vault |
| `entity` | 普通表 | 一篇笔记 / 一个文件（一行） |
| `observation` | 普通表 | 笔记里的 `- [category] ...` 行 |
| `relation` | 普通表 | 笔记声明的有向关系 |
| `accepted_change` | 普通表 | 写入被接受后的变更日志（供 `log.md` 投影） |
| `note_section` | 普通表 | 按标题切分的正文分段 |
| `search_index` | FTS5 虚表 | 关键词检索行（entity / observation / relation 各一行） |
| `search_vector_chunks` | 普通表 | 语义块清单；`id` 同时是向量表的 rowid |
| `search_vector_embeddings` | `vec0` 虚表 | 384 维向量（sqlite-vec） |

---

## 2. 实体关联图（ER）

只画主键、外键和识别字段；完整字段见第 3 节。实线是数据库外键，虚线是逻辑关联（无外键约束）。

```mermaid
erDiagram
    project ||--o{ entity : "1:N · project_id（CASCADE）"
    project ||--o{ observation : "1:N · project_id（CASCADE）"
    project ||--o{ relation : "1:N · project_id（CASCADE）"
    project ||--o{ accepted_change : "1:N · project_id（CASCADE）"
    project ||--o{ note_section : "1:N · project_id（CASCADE）"
    project ||--o{ search_vector_chunks : "1:N · project_id（CASCADE）"

    entity ||--o{ observation : "1:N · entity_id（CASCADE）"
    entity ||--o{ relation : "1:N · from_id（CASCADE）"
    entity |o--o{ relation : "1:N · to_id（SET NULL，目标可空）"
    entity ||--o{ note_section : "1:N · entity_id（CASCADE）"
    entity |o--o{ accepted_change : "1:N · entity_id（SET NULL，目标可空）"
    entity ||..o{ search_vector_chunks : "1:N · entity_id（逻辑）"
    entity ||..o{ search_index : "1:N · type=entity, id"
    observation ||..o{ search_index : "1:N · type=observation, id"
    relation ||..o{ search_index : "1:N · type=relation, id"

    search_vector_chunks ||--o| search_vector_embeddings : "1:1 · rowid = chunks.id"

    index_metadata {
        TEXT key PK
        TEXT value
    }

    project {
        INTEGER id PK
        TEXT external_id UK "确定性 UUID"
        TEXT name UK
        TEXT permalink UK "项目前缀"
        TEXT path "vault 路径"
    }

    entity {
        INTEGER id PK
        TEXT external_id UK "确定性 UUID"
        INTEGER project_id FK
        TEXT title
        TEXT note_type
        TEXT entity_metadata "frontmatter JSON"
        TEXT content_type
        TEXT permalink "可空"
        TEXT file_path
        TEXT checksum "SHA-256"
        TEXT format "小写扩展名"
        TEXT created_at
        TEXT updated_at
    }

    observation {
        INTEGER id PK
        INTEGER project_id FK
        INTEGER entity_id FK
        TEXT category "默认 note"
        TEXT content
        TEXT context
        TEXT tags "JSON 数组"
        TEXT time_kind
        TEXT valid_start
        TEXT valid_end
    }

    relation {
        INTEGER id PK
        INTEGER project_id FK
        INTEGER from_id FK
        INTEGER to_id FK "可空"
        TEXT to_name
        TEXT relation_type
        TEXT context
    }

    accepted_change {
        INTEGER id PK
        INTEGER project_id FK
        INTEGER entity_id FK "可空"
        TEXT kind "create/update/edit/move/delete"
        TEXT file_path
        TEXT previous_path
        TEXT actor
        TEXT created_at
    }

    note_section {
        INTEGER id PK
        INTEGER project_id FK
        INTEGER entity_id FK
        INTEGER level "0=前言"
        TEXT heading
        INTEGER start_line
        INTEGER end_line
        TEXT content
    }

    search_index {
        INTEGER id "type 内行 id"
        TEXT title
        TEXT content_stems
        TEXT cjk_grams
        TEXT content_snippet
        TEXT permalink
        TEXT file_path "UNINDEXED"
        TEXT type "entity/observation/relation"
        INTEGER project_id "UNINDEXED"
        INTEGER from_id "UNINDEXED"
        INTEGER to_id "UNINDEXED"
        TEXT relation_type "UNINDEXED"
        INTEGER entity_id "UNINDEXED"
        TEXT category "UNINDEXED"
        TEXT metadata "UNINDEXED"
        TEXT created_at "UNINDEXED"
        TEXT updated_at "UNINDEXED"
    }

    search_vector_chunks {
        INTEGER id PK "= vec0 rowid"
        INTEGER entity_id "逻辑关联"
        INTEGER project_id FK
        TEXT chunk_key "type:source_hash:index"
        TEXT row_key "type:id"
        TEXT chunk_text
        TEXT source_hash
        TEXT entity_fingerprint
        TEXT embedding_model
        TEXT vector_index
        TEXT embedding_status "pending/ready"
        TEXT updated_at
    }

    search_vector_embeddings {
        INTEGER rowid PK "= chunks.id"
        FLOAT embedding "float[384]"
        TEXT source_hash "auxiliary"
    }
```

端点符号同时表示基数：`||` 恰好一、`|o` 零或一、`o{` 零或多。按关系汇总：

- **1 : N（真实外键）**：`project` → `entity` / `observation` / `relation` /
  `accepted_change` / `note_section` / `search_vector_chunks`；`entity` →
  `observation` / `relation.from_id` / `note_section`；`entity` → `relation.to_id`、
  `accepted_change.entity_id`（后两者右侧的目标可空）。
- **1 : N（逻辑关联，无外键）**：`entity` → `search_vector_chunks`；
  `entity` / `observation` / `relation` → `search_index`（按 `type` + `id` 命中）。
- **1 : 1（逻辑关联）**：`search_vector_chunks.id` = `search_vector_embeddings.rowid`。

`search_index` 是 FTS5 虚表，没有主键；`(type, id)` 才是逻辑主键。它的 `id`、`project_id`、
`entity_id` 等列在 FTS5 里是 `UNINDEXED` 携带列，不参与全文索引。

---

## 3. 表结构明细

### 3.1 `index_metadata`

索引级键值对，不参与业务查询。

| 字段 | 类型 | 约束 / 默认 | 说明 |
|---|---|---|---|
| `key` | TEXT | PRIMARY KEY | 元数据键（`schema_version`、`parser_version`、`last_indexed_at`） |
| `value` | TEXT | NOT NULL | 值；数字以文本保存，读取方自行解析 |

### 3.2 `project`

一个已注册的 vault 一行。

| 字段 | 类型 | 约束 / 默认 | 说明 |
|---|---|---|---|
| `id` | INTEGER | PRIMARY KEY | 内部行 id |
| `external_id` | TEXT | NOT NULL UNIQUE | 稳定外部标识；由 `permalink` 派生的确定性 UUID |
| `name` | TEXT | NOT NULL UNIQUE | 项目名（`--project` 可用名字定位） |
| `permalink` | TEXT | NOT NULL UNIQUE | 项目 permalink；生成笔记 permalink 时的前缀 |
| `path` | TEXT | NOT NULL | vault 目录的文件系统路径 |

### 3.3 `entity`

一个被索引的文件一行。重新索引时原地更新，`id` 与 `created_at` 保持不变。

| 字段 | 类型 | 约束 / 默认 | 说明 |
|---|---|---|---|
| `id` | INTEGER | PRIMARY KEY | 内部行 id |
| `external_id` | TEXT | NOT NULL UNIQUE | 稳定外部标识；由项目 permalink + 文件路径派生的确定性 UUID，reindex 后不变 |
| `project_id` | INTEGER | NOT NULL, FK → `project(id)` ON DELETE CASCADE | 所属项目 |
| `title` | TEXT | NOT NULL | 笔记标题（frontmatter `title`，缺失时用默认值） |
| `note_type` | TEXT | NOT NULL | 归一化后的 frontmatter `type`，缺失时为 `note` |
| `entity_metadata` | TEXT | 可空 | 归一化 frontmatter 的 JSON 对象 |
| `content_type` | TEXT | NOT NULL | 文件的媒体类型，笔记为 `text/markdown` |
| `permalink` | TEXT | 可空 | 笔记 permalink；frontmatter 显式指定时原样保存，否则带项目前缀 |
| `file_path` | TEXT | NOT NULL | 项目相对路径（斜杠分隔） |
| `checksum` | TEXT | 可空 | 原始文件字节的 SHA-256；增量索引和 `expected_checksum` 的判据 |
| `format` | TEXT | 可空 | 小写文件扩展名（`md`、`json`、`png` …），0.24.0 #1455 |
| `created_at` | TEXT | NOT NULL | frontmatter `created`；缺失时回退到写入该行的时间（参考实现实测如此，不是文件 ctime） |
| `updated_at` | TEXT | NOT NULL | frontmatter `modified`；缺失时回退到文件 mtime |

时间戳为存储格式 `YYYY-MM-DD HH:MM:SS.ffffff`（本地时间，无时区偏移）。

唯一约束：`(permalink, project_id)`（仅 `permalink IS NOT NULL` 时）、`(file_path, project_id)`。

### 3.4 `observation`

一条观察行：Markdown 里的 `- [category] content #tag (context)`。

| 字段 | 类型 | 约束 / 默认 | 说明 |
|---|---|---|---|
| `id` | INTEGER | PRIMARY KEY | 内部行 id |
| `project_id` | INTEGER | NOT NULL, FK → `project(id)` ON DELETE CASCADE | 所属项目 |
| `entity_id` | INTEGER | NOT NULL, FK → `entity(id)` ON DELETE CASCADE | 来源笔记 |
| `category` | TEXT | NOT NULL DEFAULT `'note'` | `[category]` 的自由文本；行内没有时用 `note` |
| `content` | TEXT | NOT NULL | 观察正文 |
| `context` | TEXT | 可空 | 可选的 `(context)` 后缀 |
| `tags` | TEXT | NOT NULL DEFAULT `'[]'` | 行内标签，JSON 字符串数组 |
| `time_kind` | TEXT | 可空 | `@effective` / `@valid` 等限定符声明的有效时间类型，0.24.0 #1426 |
| `valid_start` | TEXT | 可空 | 有效时间区间起点（含） |
| `valid_end` | TEXT | 可空 | 有效时间区间终点（**不含**）；瞬时值同时写入两端 |

### 3.5 `relation`

一条由笔记声明的有向关系（`[[target]]` 或 `[[relation: target]]`）。

| 字段 | 类型 | 约束 / 默认 | 说明 |
|---|---|---|---|
| `id` | INTEGER | PRIMARY KEY | 内部行 id |
| `project_id` | INTEGER | NOT NULL, FK → `project(id)` ON DELETE CASCADE | 所属项目 |
| `from_id` | INTEGER | NOT NULL, FK → `entity(id)` ON DELETE CASCADE | 声明方（源）笔记 |
| `to_id` | INTEGER | 可空, FK → `entity(id)` ON DELETE SET NULL | 解析后的目标笔记；目标不存在时为 NULL |
| `to_name` | TEXT | NOT NULL | wikilink 原文（`notes/simple`、`projects/beta\|Beta`） |
| `relation_type` | TEXT | NOT NULL | 关系标签；普通正文 wikilink 为 `links_to` |
| `context` | TEXT | 可空 | 可选的 `(context)` 后缀 |

唯一约束：`(from_id, to_name, relation_type)`。

> 删除目标笔记时 `to_id` 被置 NULL，关系保留为“未解析”状态（0.24.0 #1344）；
> 删除源笔记时随 `from_id` 级联删除。

### 3.6 `accepted_change`

每次写入被接受后追加一行，供 `log.md` 投影按发生顺序读取（0.24.0 #1422）。

| 字段 | 类型 | 约束 / 默认 | 说明 |
|---|---|---|---|
| `id` | INTEGER | PRIMARY KEY | 内部行 id，同时是日志顺序（`ORDER BY id DESC` 为最新在前） |
| `project_id` | INTEGER | NOT NULL, FK → `project(id)` ON DELETE CASCADE | 所属项目 |
| `entity_id` | INTEGER | 可空, FK → `entity(id)` ON DELETE SET NULL | 涉及的笔记；笔记删除后置 NULL，日志行保留 |
| `kind` | TEXT | NOT NULL | `create` / `update` / `edit` / `move` / `delete` |
| `file_path` | TEXT | NOT NULL | 变更后的路径（move 为新路径） |
| `previous_path` | TEXT | 可空 | move 之前的路径，用于日志的 “moved from” 行 |
| `actor` | TEXT | 可空 | 调用方身份；本地运行时为空，不伪造来源 |
| `created_at` | TEXT | NOT NULL | 写入被接受的时间 |

### 3.7 `note_section`

按标题切分的正文分段，供 POSIX 风格读取工具按 section 定位（0.24.0 #1398）。

| 字段 | 类型 | 约束 / 默认 | 说明 |
|---|---|---|---|
| `id` | INTEGER | PRIMARY KEY | 内部行 id |
| `project_id` | INTEGER | NOT NULL, FK → `project(id)` ON DELETE CASCADE | 所属项目 |
| `entity_id` | INTEGER | NOT NULL, FK → `entity(id)` ON DELETE CASCADE | 所属笔记 |
| `level` | INTEGER | NOT NULL DEFAULT `0` | 标题层级 1–6；`0` 表示第一个标题之前的前言 |
| `heading` | TEXT | NOT NULL DEFAULT `''` | 标题文本（不含 `#`）；前言为空串 |
| `start_line` | INTEGER | NOT NULL | 分段首行（1-based） |
| `end_line` | INTEGER | NOT NULL | 分段末行（1-based，**含**） |
| `content` | TEXT | NOT NULL | 分段文本：标题行加其下所有子章节 |

### 3.8 `search_index`（FTS5 虚表）

关键词检索行。`type` + `id` 定位来源行；entity、observation、relation 各写一行。

| 字段 | FTS5 索引 | 说明 |
|---|---|---|
| `id` | UNINDEXED | 来源行 id（`type` 决定它指向哪张表） |
| `title` | 索引 | 展示标题 |
| `content_stems` | 索引 | 文本变体拼接结果（标题、正文、标签、路径）；名称是历史遗留，实际不做词干化 |
| `cjk_grams` | 索引 | CJK 单字 + 双字 gram，以空格分隔（0.24.0 #1294） |
| `content_snippet` | 索引 | 展示/回填用的正文片段 |
| `permalink` | 索引 | 行的 permalink |
| `file_path` | UNINDEXED | 所属文件的项目相对路径 |
| `type` | UNINDEXED | `entity` / `observation` / `relation` |
| `project_id` | UNINDEXED | 所属项目 |
| `from_id` | UNINDEXED | 关系源 entity id（relation 行） |
| `to_id` | UNINDEXED | 关系目标 entity id；未解析时 NULL |
| `relation_type` | UNINDEXED | 关系标签（relation 行） |
| `entity_id` | UNINDEXED | 所属 entity id |
| `category` | UNINDEXED | 观察类别（observation 行） |
| `metadata` | UNINDEXED | 从所属 entity 复制的 JSON 元数据 |
| `created_at` | UNINDEXED | 所属 entity 的创建时间 |
| `updated_at` | UNINDEXED | 所属 entity 的修改时间 |

分词配置：`tokenize='unicode61 tokenchars 0x2F'`（保留 `/`），`prefix='1,2,3,4'`。
虚表没有外键，删除 entity 时由存储层显式删除对应 FTS 行。

### 3.9 `search_vector_chunks`

语义块清单（普通表），向量本身放在下面的 `vec0` 虚表里。

| 字段 | 类型 | 约束 / 默认 | 说明 |
|---|---|---|---|
| `id` | INTEGER | PRIMARY KEY AUTOINCREMENT | 清单行 id，同时是 `vec0` 向量的 `rowid` |
| `entity_id` | INTEGER | NOT NULL（无外键） | 所属 entity id；逻辑关联，不建 FK |
| `project_id` | INTEGER | NOT NULL, FK → `project(id)` ON DELETE CASCADE | 所属项目 |
| `chunk_key` | TEXT | NOT NULL | 内容寻址键 `type:source_hash:index`；未改动的块重新索引后键不变（0.24.0 #1691） |
| `row_key` | TEXT | NOT NULL DEFAULT `''` | 块切自哪一条搜索行，格式 `type:id` |
| `chunk_text` | TEXT | NOT NULL | 实际嵌入的文本 |
| `source_hash` | TEXT | NOT NULL | `chunk_text` 的 SHA-256；不变则复用已存向量 |
| `entity_fingerprint` | TEXT | NOT NULL | 所属 entity 全部块集合的指纹，用于检测过期向量 |
| `embedding_model` | TEXT | NOT NULL | 生成向量的模型 |
| `vector_index` | TEXT | NOT NULL | 向量后端标记：`sqlite-vec`（旧库可能为 `blob`） |
| `embedding_status` | TEXT | NOT NULL, CHECK (`pending` / `ready`) | 向量写入前 `pending`，写入后 `ready` |
| `updated_at` | TEXT | NOT NULL DEFAULT CURRENT_TIMESTAMP | 清单行（及其向量）最近写入时间 |

唯一约束：`(project_id, row_key, chunk_key)`。

### 3.10 `search_vector_embeddings`（sqlite-vec `vec0` 虚表）

| 字段 | 类型 | 说明 |
|---|---|---|
| `rowid` | 隐式 INTEGER | 等于 `search_vector_chunks.id` |
| `embedding` | `float[384]` | 块文本的 384 维 L2 归一化向量 |
| `source_hash` | TEXT（auxiliary，`+source_hash`） | 嵌入文本的哈希，用于回连/校验 `search_vector_chunks.source_hash` |

---

## 4. 索引清单

| 索引 | 表 | 定义 |
|---|---|---|
| `uix_entity_permalink_project` | `entity` | UNIQUE `(permalink, project_id)` WHERE `permalink IS NOT NULL` |
| `uix_entity_file_path_project` | `entity` | UNIQUE `(file_path, project_id)` |
| `ix_entity_project_id` | `entity` | `(project_id)` |
| `ix_entity_note_type` | `entity` | `(note_type)` |
| `ix_observation_entity_id` | `observation` | `(entity_id)` |
| `ix_observation_category` | `observation` | `(category)` |
| `ix_observation_valid_start` | `observation` | `(valid_start)` |
| `ix_relation_from_id` | `relation` | `(from_id)` |
| `ix_relation_to_id` | `relation` | `(to_id)` |
| `ix_relation_type` | `relation` | `(relation_type)` |
| `ix_accepted_change_project` | `accepted_change` | `(project_id, id DESC)` |
| `ix_note_section_entity_id` | `note_section` | `(entity_id)` |
| `ix_note_section_heading` | `note_section` | `(heading)` |
| `idx_search_vector_chunks_project_entity` | `search_vector_chunks` | `(project_id, entity_id)` |
| `uix_search_vector_chunks_entity_key` | `search_vector_chunks` | UNIQUE `(project_id, row_key, chunk_key)` |

FTS5 与 `vec0` 虚表会自行创建内部索引，不在上表列出。

---

## 5. 外键与级联行为

| 子表字段 | 父表 | 父 → 子 基数 | 删除父行时 |
|---|---|---|---|
| `entity.project_id` | `project.id` | 1 : N | CASCADE |
| `observation.project_id` | `project.id` | 1 : N | CASCADE |
| `observation.entity_id` | `entity.id` | 1 : N | CASCADE |
| `relation.project_id` | `project.id` | 1 : N | CASCADE |
| `relation.from_id` | `entity.id` | 1 : N | CASCADE |
| `relation.to_id` | `entity.id` | 1 : N（子侧可空） | SET NULL（关系保留为未解析） |
| `accepted_change.project_id` | `project.id` | 1 : N | CASCADE |
| `accepted_change.entity_id` | `entity.id` | 1 : N（子侧可空） | SET NULL（日志行保留） |
| `note_section.project_id` | `project.id` | 1 : N | CASCADE |
| `note_section.entity_id` | `entity.id` | 1 : N | CASCADE |
| `search_vector_chunks.project_id` | `project.id` | 1 : N | CASCADE |

`search_vector_chunks.entity_id`、`search_index` 的全部分列、`search_vector_embeddings.rowid`
都是逻辑关联，没有数据库外键；删除路径由存储层显式清理。

---

## 6. Schema 版本与迁移

版本号写入 `index_metadata` 的 `schema_version`。

| 版本 | 形状 |
|---|---|
| 1 | 0.23.2 基线：没有 `entity.format`、observation 有效时间三列、`search_vector_chunks.row_key`；向量存在普通 BLOB 表 |
| 2 | 0.24 形状：补齐上述列；`relation.to_id` 改为 `ON DELETE SET NULL`；唯一索引改为 `(project_id, row_key, chunk_key)`；向量仍为 BLOB |
| 3 | 向量存储迁移到 sqlite-vec `vec0`；`vector_index = 'sqlite-vec'`，旧 BLOB 向量原地搬运，不重新嵌入 |

迁移入口是 `schema::migrate()`：没有 `index_metadata` 时执行完整 DDL；有旧版本时先做
`upgrade_from_v1`（v1 → v2），再执行 `CREATE ... IF NOT EXISTS`，最后做
`upgrade_vector_storage`（BLOB → `vec0`）并写入当前版本号。

---

## 7. 如何检查本地索引

```bash
DB=~/.config/auto-memory/memory.db

# 全部 DDL（包含 -- 字段注释）
sqlite3 "$DB" .schema

# 当前 schema 版本
sqlite3 "$DB" "SELECT value FROM index_metadata WHERE key = 'schema_version';"

# 单表字段
sqlite3 "$DB" "PRAGMA table_info(entity);"

# 外键与级联
sqlite3 "$DB" "PRAGMA foreign_key_list(observation);"

# FTS5 / vec0 虚表也在 sqlite_master 里
sqlite3 "$DB" "SELECT name, sql FROM sqlite_master WHERE sql LIKE 'CREATE VIRTUAL TABLE%';"
```

---

## 8. 相关文档

| 想知道 | 看这里 |
|---|---|
| 权威 DDL 与迁移代码 | `src/storage/schema.rs` |
| Markdown → 表行的字段契约 | [data-format.md](data-format.md) |
| 表关系的中文架构讲解 | [architecture-guide.md](architecture-guide.md) §2 |
| 实体 / 观察 / 关系概念入门 | [knowledge-graph.md](knowledge-graph.md) |
| 向量块如何切分与入库 | [vector-pipeline-tutorial.md](vector-pipeline-tutorial.md) |
| 增量索引与向量复用 | [incremental-indexing-tutorial.md](incremental-indexing-tutorial.md) |
