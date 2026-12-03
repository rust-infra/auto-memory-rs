# 分块与向量复用分析归档（2026-11-29）

> 归档对象：`src/search/chunking.rs` 的切块流水线，以及 `src/indexing/service.rs`
> 的 `build_embedding_rows` / `reindex_embeddings` / `reindex_entity_embeddings`。
>
> 对照实现：本机 uv 缓存中的 **basic-memory 0.24.0**
> （`basic_memory/repository/semantic_chunking.py`、`semantic_vector_sync.py`）。
>
> 行号以 2026-11-29 的工作树为准；该文件正被并行修改，引用代码时请优先按函数名定位。

---

## 0. 结论摘要

切块是标准的**结构感知分块**：

```text
标题（硬边界） > 源文本行（软边界） > 字符窗口（兜底）
```

- 阶段一按标题切 section；阶段二按 900 字符预算打包，标题永远开启新块。
- 超长 section 按**行**打包；只有**单行自身**超过 900 字符时，才退化为
  900 字符窗口 + 120 字符重叠。
- 重叠只存在于单行兜底路径，行打包、section 拼接都不重叠。
- 900 字符按 Unicode `char` 计数，不是 token。

三个值得记录的风险：

| 风险 | 位置 | 影响 |
|---|---|---|
| `chunk_key` 第三段是行内块序号，不是内容出现序号 | `chunking.rs` `build_chunk_records` | 在笔记前部插入/删除块会让后续块 key 全变，破坏增量复用 |
| `entity_fingerprint` 按 search row 分组，不是按 entity | `service.rs` `build_embedding_rows` | 与 0.24.0 参考实现及本地 schema 注释不一致；`inspect` 的指纹语义失真 |
| 指纹/拥有者查找各有一遍 O(rows × chunks) 扫描 | `service.rs` `build_embedding_rows` | 大 vault 上出现平方级字符串比较 |

---

## 1. 输入：三种 search row 如何拼文本

`compose_row_source_text`（`src/search/chunking.rs:59`）按 `item_type` 取不同字段，
用 `\n\n` 连接并丢弃空字段：

| item_type | 参与字段（顺序） |
|---|---|
| `entity` | `title`、`permalink`、`content_snippet` |
| `observation` | `title`、`permalink`、`category`、`content_snippet` |
| `relation` | `title`、`permalink`、`relation_type`、`content_snippet` |

这些字段来自 `search_index` 行，构造点在 `src/search/index_rows.rs`：

- `entity_row`（`:120`）：`title` 是笔记标题，`content_snippet` 是正文。
- `observation_row`（`:163`）：`title = "{category}: {content 前 100 字}..."`，
  `content_snippet` 是完整观察内容；解析器按行提取观察，所以正常内容不含换行。
- `relation_row`（`:204`）：`title = "{from_title} -> {to_title}"`，
  `content_snippet` **恒为 `None`**，`relation_type` 是关系标签。

---

## 2. 切块执行流程

入口是 `build_chunk_records`（`chunking.rs:217`）：对每条 `SemanticRow` 调用
`compose_row_source_text` → `split_text_into_chunks`，然后为每个块生成：

```text
source_hash = SHA-256(chunk_text)
chunk_key   = "{item_type}:{source_hash}:{chunk_index}"
row_key     = "{item_type}:{row.id}"
```

### 2.1 阶段一：按标题切 section

`split_text_into_chunks`（`chunking.rs:89`）先 `trim`、把 CRLF 归一化，然后逐行扫描：

```rust
for line in normalized.split('\n') {
    if is_header_line(line) && !current_section.is_empty() {
        sections.push(current_section.join("\n").trim().to_owned());
        current_section = vec![line];
    } else {
        current_section.push(line);
    }
}
```

- 标题行判定：`trim_start` 后 1~6 个 `#`，且后面必须跟空白（`chunking.rs:279`）。
  因此 `#title`、`#######` 不算标题。
- 产出的不变量：每个 section 要么是首个标题前的前言，要么第一行就是标题；
  标题不会出现在 section 中间。

### 2.2 阶段二：打包、标题保护、大小预算

`chunking.rs:111-145` 遍历 sections，维护 `current_chunk`：

```text
对每个 section：
  1) 若 section 首行是标题，且 current_chunk 非空
        → 先 flush current_chunk（标题不能和前文合并）
  2) 若 section 长度 > 900
        → flush current_chunk
        → split_long_section(section)
        → 前 n-1 块定稿，最后一块放回 current_chunk（保持开放）
  3) 否则
        candidate = current_chunk ? current_chunk + "\n\n" + section : section
        candidate <= 900 → current_chunk = candidate
        否则              → flush current_chunk；current_chunk = section
循环结束 → flush current_chunk
最后 trim 并丢弃空块
```

“最后一块保持开放”意味着：超长 section 的最后一块如果还没到预算，可能和下一个
非标题 section 合并，所以“超长 section 分成 3 块”不必然等于最终输出 3 块。

### 2.3 超长 section：按行打包

`split_long_section`（`chunking.rs:157-192`）：

- 逐行累加，行间用 `\n` 连接，`char_len(candidate) <= 900` 就继续。
- 放不下就在**这一行之前** flush，行本身不拆。
- 单行自身 > 900 → flush 已攒的行，调用 `split_by_char_window(line)` 兜底。
- 完成后每个块 `trim()`，丢弃空块。

### 2.4 单行兜底：900 字符窗口 + 120 重叠

`split_by_char_window`（`chunking.rs:194-214`）：

```rust
let text: Vec<char> = paragraph.trim().chars().collect();
let mut start = 0;
loop {
    let end = (start + 900).min(text.len());
    // text[start..end]，trim 后入列
    if end >= text.len() { break; }
    start = end.saturating_sub(120);   // 下一块回退 120 字符
}
```

- 按 Unicode 字符切，不按字节。
- 相邻窗口重叠 120 字符（900 的约 13%）。
- 最后一个窗口通常更短；每块 trim，边界空白可能被去掉。
- 这是整个流水线中**唯一**产生重叠的地方。

### 2.5 与向量层的衔接

`reindex_embeddings`（`service.rs:455`）与 `reindex_entity_embeddings`（`:486`）
共用 `build_embedding_rows`（`:603`）：

1. `semantic_rows` 读取项目内 search rows；项目级路径先过滤 `embed: false` 的 entity。
2. `vector_embeddings` / `entity_vector_embeddings` 读取同模型、`ready` 的旧向量。
3. `build_chunk_records` 切块。
4. 按 `chunk_key` 查旧向量：`source_hash` 相同 → `reused`；否则进 `pending` 并 `embedded++`。
5. 所有 pending 文本一次批量 embedding。
6. 按 `row_key` 找回 `entity_id`，复用旧向量或取新向量，生成 `VectorRow`。
7. `replace_vector_index`（项目级）或 `replace_entity_vector_index`（单实体）在一个事务里
   删除旧 scope 的全部向量行并写入新行。

项目级路径仍是“全量重建”（即使全部复用也会重写清单）；写路径和 MCP 单实体路径
已经改为按 entity 替换。

---

## 3. 详细例子

以下例子里的 `sha(...)` 代表该块文本的 SHA-256，`:0/:1/...` 是**该行内**的块序号。

### 3.1 entity：正文含标题 → 3 块

```text
id:               10
item_type:        entity
title:            "Rust 项目"
permalink:        "oracle/projects/rust"
content_snippet:
# 背景

离线优先。

# 方案

用 SQLite FTS5。
```

组合文本：

```text
Rust 项目

oracle/projects/rust

# 背景

离线优先。

# 方案

用 SQLite FTS5。
```

阶段一：

```text
S1 = "Rust 项目\n\noracle/projects/rust"     ← 首个标题前的前言
S2 = "# 背景\n\n离线优先。"
S3 = "# 方案\n\n用 SQLite FTS5。"
```

阶段二：

| section | 首行标题？ | 动作 |
|---|---|---|
| S1 | 否 | 攒进 `current_chunk` |
| S2 | 是 | `current_chunk` 非空 → flush S1 |
| S3 | 是 | `current_chunk` 非空 → flush S2 |
| 结束 | — | flush S3 |

```text
c0 = S1
c1 = S2
c2 = S3

entity:<sha(S1)>:0
entity:<sha(S2)>:1
entity:<sha(S3)>:2
row_key = entity:10
```

注意：`## 约束` 这类 2~6 级标题同样触发，标题级别不影响边界。

### 3.2 observation：内容以 `# ` 开头 → 2 块

输入笔记行：

```markdown
- [note] # 回滚
```

`observation_row` 会生成：

```text
id:               23
item_type:        observation
title:            "note: # 回滚..."
permalink:        "oracle/notes/runbook/observations/note/rollback"
category:         "note"
content_snippet:  "# 回滚"
```

组合文本：

```text
note: # 回滚...

oracle/notes/runbook/observations/note/rollback

note

# 回滚
```

关键点：第一行 `note: # 回滚...` 的 `#` 不在行首，**不是标题**；最后一行
`# 回滚` 才是。

```text
S1 = "note: # 回滚...\n\noracle/.../rollback\n\nnote"
S2 = "# 回滚"
```

阶段二：S1 攒入；S2 是标题且 current 非空 → flush S1；结束 flush S2。

```text
observation:<sha(S1)>:0
observation:<sha(S2)>:1
row_key = observation:23
```

普通的 `- [fact] 离线优先` 没有行首标题，所以只有一段 section、一个块。

### 3.3 relation：`relation_type` 是 `# 相关` → 2 块

`relation_row` 的 `content_snippet` 恒为 `None`，只有 title、permalink、
relation_type 三段。解析器允许带引号的标签原样保留 `#`：

```markdown
- "# 相关" [[Alpha Project]]
```

```text
id:               5
item_type:        relation
title:            "simple -> Alpha Project"
permalink:        "oracle/notes/simple/links-to/oracle/projects/alpha"
relation_type:    "# 相关"
content_snippet:  None
```

组合文本：

```text
simple -> Alpha Project

oracle/notes/simple/links-to/oracle/projects/alpha

# 相关
```

```text
S1 = "simple -> Alpha Project\n\noracle/.../alpha"
S2 = "# 相关"

relation:<sha(S1)>:0
relation:<sha(S2)>:1
row_key = relation:5
```

普通的 `links_to` 第三行不是标题，所以 relation 正常只有 1 个块。relation 的多块
更常见的来源是组合文本超过 900 字符时的大小预算，而不是标题。

### 3.4 超长 section：S2 → S2.1 / S2.2 / S2.3

```text
title:      "Rust 项目"
permalink:  "oracle/projects/rust"
content_snippet:
# 大章节

L01 … L24（共 24 行，每行正好 100 个 a）

# 方案

用 SQLite FTS5。
```

阶段一：

```text
S1 = "Rust 项目\n\noracle/projects/rust"          (29 字符)
S2 = "# 大章节\n\n" + L01…L24                      (2430 字符 > 900)
S3 = "# 方案\n\n用 SQLite FTS5。"
```

阶段二：

| 输入 | 动作 | 结果 |
|---|---|---|
| S1 | 非标题 | `current_chunk = S1` |
| S2 | 标题 → flush S1；S2 > 900 | c0 = S1 |
| S2 拆分 | `split_long_section` | 见下 |
| S3 | 标题 → flush S2.3 | c3 = S2.3；`current_chunk = S3` |
| 结束 | flush S3 | c4 = S3 |

`split_long_section(S2)` 的精确计算：

- `split_long_section` 按行打包：先加入标题 `# 大章节`（5 字符），再加入空行，
  `current` 变为 6 字符（`5 + 1` 个换行）；之后每个内容行贡献 `1 (换行) + 100 = 101`。
- 加完 L08：`6 + 8 × 101 = 814` ≤ 900；再加 L09：`915` > 900 → 断开。
- S2.2 从 L09 开始，8 行：`8 × 100 + 7 = 807`；加 L17 变 `908` → 断开。
- S2.3 = L17…L24：`807`。

```text
S2.1 = "# 大章节\n\n" + L01…L08   (814)
S2.2 = L09…L16                    (807)
S2.3 = L17…L24                    (807)
```

`split_long_section` 返回 `[S2.1, S2.2, S2.3]`。阶段二 pop 最后一块作为
`current_chunk`，先把 S2.1、S2.2 定稿；S3 是标题，flush S2.3。

最终：

```text
c0 = S1
c1 = S2.1
c2 = S2.2
c3 = S2.3
c4 = S3

entity:<sha(c0)>:0
entity:<sha(c1)>:1
entity:<sha(c2)>:2
entity:<sha(c3)>:3
entity:<sha(c4)>:4
row_key = entity:10
```

`chunk_key` 的第三段只是最终块序号，不是 `S2.1` 这种标签。

### 3.5 单行超长 + 重叠：完整流程

```text
title:      "Rust 项目"
permalink:  "oracle/projects/rust"
content_snippet:
# 背景

短文本。

# 长行

b × 2000

# 末尾

收尾。
```

阶段一：

```text
S1 = "Rust 项目\n\noracle/projects/rust"
S2 = "# 背景\n\n短文本。"
S3 = "# 长行\n\n" + b×2000                ← > 900
S4 = "# 末尾\n\n收尾。"
```

阶段二：

| 输入 | 动作 | 结果 |
|---|---|---|
| S1 | 非标题 | `current_chunk = S1` |
| S2 | 标题 → flush S1；S2 ≤ 900 | c0 = S1；`current_chunk = S2` |
| S3 | 标题 → flush S2；S3 > 900 | c1 = S2 |
| S3 拆分 | `split_long_section` | 见下 |
| S4 | 标题 → flush W3 | c5 = W3；`current_chunk = S4` |
| 结束 | flush S4 | c6 = S4 |

`split_long_section(S3)`：

```text
lines = ["# 长行", "", b×2000]

current  = "# 长行"
+ ""     → "# 长行\n" (5 字符)
遇到 b×2000 → 单行 > 900：
               flush "# 长行"
               split_by_char_window(b×2000)：
                 W1 = b[0..900)       900
                 W2 = b[780..1680)    900   ← 与 W1 重叠 120
                 W3 = b[1560..2000)   440   ← 与 W2 重叠 120

返回 ["# 长行", W1, W2, W3]
```

阶段二 pop W3 作为 `current_chunk`，先定稿 `"# 长行"`、W1、W2。

最终块：

```text
c0 = "Rust 项目\n\noracle/projects/rust"
c1 = "# 背景\n\n短文本。"
c2 = "# 长行"                    ← 标题单独成块（下一行太长被 flush）
c3 = b[0..900)
c4 = b[780..1680)                ← 与 c3 重叠 120
c5 = b[1560..2000)               ← 与 c4 重叠 120
c6 = "# 末尾\n\n收尾。"

entity:<sha(c0)>:0
entity:<sha(c1)>:1
entity:<sha(c2)>:2
entity:<sha(c3)>:3
entity:<sha(c4)>:4
entity:<sha(c5)>:5
entity:<sha(c6)>:6
```

本例 c3 和 c4 的文本恰好相同（都是 900 个 `b`），所以 `source_hash` 相同，但
第三段序号 `:3`/`:4` 不同，`chunk_key` 仍是两条独立记录，会各自查询、各自嵌入。

### 3.6 observation 的单行超长：preamble + 窗口

输入观察行 `- [note] b×2000`：

```text
title:            "note: " + b×100 + "..."
permalink:        "oracle/notes/runbook/observations/note/bbb..."
category:         "note"
content_snippet:  b×2000
```

组合文本没有行首标题 → 阶段一只产生一个 section（但超过 900）。阶段二进入
`split_long_section`：

- title、空行、permalink、category 先被攒成 preamble；遇到 b×2000 时 flush。
- `split_by_char_window(b×2000)` 产生 W1/W2/W3（900/900/440，各重叠 120）。

最终：

```text
c0 = "note: bbb...\n\noracle/.../bbb...\n\nnote"
c1 = W1
c2 = W2
c3 = W3

observation:<sha(c0)>:0
observation:<sha(W1)>:1
observation:<sha(W2)>:2
observation:<sha(W3)>:3
```

注意 preamble 之后紧接着窗口，没有“只含标题”的中间块，因为标题和 permalink 都在
同一个 section 的前部，被一起打包。

### 3.7 例子汇总

| 场景 | 触发点 | 阶段一 section | 最终块 |
|---|---|---|---|
| entity 多标题 | 正文标题 | S1 前言 + S2 + S3 | 3 |
| observation 标题内容 | `content_snippet` 以 `# ` 开头 | S1 前言+正文 + S2 | 2 |
| relation 标题型 type | `relation_type = "# 相关"` | S1 + S2 | 2 |
| entity 超长 section | S2 > 900，按行打包 | S1 + S2 + S3 | 5（含 S2 的 3 块） |
| entity 单行超长 | 单行 2000 字符 | S1…S4 | 7（含 3 个重叠窗口） |
| observation 单行超长 | content 2000 字符 | 1 个 section | 4（preamble + 3 窗口） |

---

## 4. 重叠语义

- 常量：`MAX_VECTOR_CHUNK_CHARS = 900`、`VECTOR_CHUNK_OVERLAP_CHARS = 120`
  （`chunking.rs:17,19`）。
- 只在 `split_by_char_window` 使用（唯一引用点 `chunking.rs:211`）。
- 窗口起点：`start = end - 120`，所以相邻窗口有 120 字符重复。
- 每个窗口是独立文本 → 独立 `source_hash` → 独立 `chunk_key`；重叠区间会被嵌入两次
  （同文本但不同序号时 `source_hash` 相同、`chunk_key` 不同）。
- 价值：跨 900 边界的事实/句子不会完全丢失。
- 代价：
  - 存储和 embedding 成本上升；
  - 检索可能命中高度相似的两块；
  - **位置敏感**：在长行前部插入字符会让后续所有窗口的起点平移，全部重嵌。
    这与按行打包的块不同。

---

## 5. 与 0.24.0 参考实现的差异

| 主题 | 本地实现 | basic-memory 0.24.0 | 影响 |
|---|---|---|---|
| chunk key 第三段 | 行内 `chunk_index`（`chunking.rs` 的 `build_chunk_records`，`chunking.rs:217-238`） | 同一 `(type, source_hash)` 的 `occurrence` 计数（`semantic_chunking.py:99-153`） | 本地在插入/删除前部块时会让后续块 key 变化；参考实现位置无关 |
| FTS 重复逻辑行 | 未去重 | 先按 `(type, row_id, chunk_index)` 折叠（`semantic_chunking.py:109-140`） | 理论上重复 `(type,id)` 会让同 `(row_key, chunk_key)` 重复，触发唯一索引失败 |
| fingerprint 粒度 | 每个 **search row** 一组（`service.rs:610-625`） | 每个 **entity** 一组（`semantic_vector_sync.py:988,1039`） | golden `chunks.json` 中同一 entity 的 entity/observation/relation 块共享同一指纹；本地不是 |
| fingerprint payload | 仅 `(chunk_key, source_hash)` | 另含 `source_row_id`、`chunk_index`（`semantic_chunking.py:154-181`） | 参考实现能在行 id 重建、文本不变时让指纹变化，本地不能 |
| 超长 section trim | 每块 `trim()`（`chunking.rs:187-191`） | 只丢块首尾空行并 `rstrip()`，保留剩余行缩进（`semantic_chunking.py:230-278`） | 本地 chunk 若从嵌套列表/代码块中间开始，会丢缩进，改变嵌入文本的 Markdown 意义 |
| 已有向量读取 | 按 `chunk_key`，不检查 `vector_index` | `existing_by_key` 按 entity，并检查 `vector_index in {"", current}` | 旧 backend 行可能被误复用（本地写入时统一为 `sqlite-vec`，实际风险低） |
| 跳过不变实体 | 项目级全量重写；单实体路径按 entity 替换 | 指纹/模型全匹配则整实体跳过（`semantic_vector_sync.py:1050-1075`） | 本地单实体路径仍会重写该实体全部清单行 |

代码注释“Fingerprints are per owning search row, so group ... the way the reference
does”（`service.rs:610`）与 0.24.0 源码不符：参考实现是 per entity。这一条要么修实现，
要么改注释和 `docs/database-schema.md:345` 的措辞。

---

## 6. 复杂度与工程风险

### 6.1 两处 O(rows × chunks)

`build_embedding_rows`（`service.rs:603`）中：

- 指纹循环：每条 row 扫描全部 records（`:612-625`）。
- `owner_of`：每个 chunk 线性扫描 `rows`（`:665-673`）。

`rows ≈ 5N`、`chunks ≈ 8N` 时是 O(N²) 字符串比较。建议：

```rust
// 一次分组
let mut by_row: HashMap<&str, Vec<&ChunkRecord>> = HashMap::new();
for record in &records {
    by_row.entry(record.row_key.as_str()).or_default().push(record);
}

// 一次建表
let owners: HashMap<(&str, i64), Option<i64>> =
    rows.iter().map(|r| ((r.item_type.as_str(), r.id), r.entity_id)).collect();
```

更彻底的做法是让 `ChunkRecord` 直接携带 `entity_id`，删掉 `owner_of`。

### 6.2 单批 embedding 与内存

- 所有 pending 文本一次交给 provider；没有分批或按 entity 分片。
- 内存中同时存在：`existing` 解码后的旧向量、`vector_rows` 的克隆、`replace_*`
  的 `rows.to_vec()`、SQLite `temp_store=MEMORY` 的暂存表。10 万块 × 384 维 f32
  ≈ 150 MB/份。
- `embed_documents` 是同步 CPU 调用；现在写路径和 MCP 也会调用单实体重嵌，
  在 async 上下文中会阻塞 tokio worker，值得用 `spawn_blocking` 包裹。

### 6.3 报告口径

`EmbeddingReport.chunks/reused/embedded` 是计划值：`owner_of` 返回 `None` 或向量为空
时记录被跳过，但计数已加。建议增加 `written/skipped`，或按 `vector_rows.len()` 计数。

### 6.4 向量校验

- 未校验 `vector.len() == provider.dimensions()`；维度不对会在事务内删除旧行后由
  vec0 INSERT 抛出底层错误。
- `fresh.get(...).unwrap_or_default()` 把缺失向量静默变成空向量再跳过，掩盖上游 bug。

### 6.5 重复 chunk key

同一 entity 的不同行出现完全相同文本时，本地会得到相同 `chunk_key`（不同 `row_key`），
`existing`/`fresh` 以 `chunk_key` 为唯一键会合并两条记录。搜索通常无害（同文本同向量），
但清单形状、计数和“不同 occurrence 分别嵌入”的语义与参考不同。

---

## 7. 行业实践评估

### 7.1 属于主流做法的部分

- **先结构、后尺寸**：标题作为硬边界，是 Markdown 分块的常见策略。
- **不在语义单元中间硬切**：行优先、字符窗口兜底，符合 recursive splitter 的降级思路。
- **10%–20% 重叠**：120/900 ≈ 13%，落在常用区间；仅用于最坏路径，属于成本友好的取舍。
- **标题/permalink 进入嵌入文本**：接近轻量版 contextual retrieval。
- **observation / relation 单独成行**：领域建模上的加分项，事实级检索不依赖长文切分。
- **内容哈希做块身份**：数据管道里常见，适合增量 embedding。

### 7.2 与更成熟做法的差距

- **字符预算 ≠ token 预算**。900 字符英文约 200–300 token，没问题；900 字符中文可能
  接近或超过参考模型 `bge-small-en-v1.5` 的 512-token 上限，存在截断风险。业界通常按
  tokenizer 计长。
- **没有句子级降级**。Markdown 段落常是一整行，超长段落会直接走字符窗口，可能从句子
  中间切开；recursive splitter 会先尝试句子边界。
- **重叠只在兜底路径**。全量重叠是召回优先策略，这里是省成本策略，属于合理取舍。
- **标题硬边界会制造短块**，极端情况下只有标题成块；可通过最小块长合并调优。
- **content-addressed 但位置敏感**：第三段用位置序号，削弱了内容寻址的复用价值；
  参考实现的 `occurrence` 更彻底。

### 7.3 总体判断

对于一个以短笔记、标题结构清晰的 Markdown vault 为目标的本地工具，这套设计
**合理且务实**；作为通用 RAG 分块器则属于“合格但不先进”。主要改进点是 token 预算、
句子级 fallback、以及 chunk key 的 occurrence 语义。

---

## 8. 修复建议（按优先级）

| 优先级 | 项 | 动作 | 测试 |
|---|---|---|---|
| P1 | chunk key 位置敏感 | 第三段改为按 `(type, source_hash)` 在 entity 内的 occurrence 计数 | 在笔记顶部插入一个标题 section，断言其余块 `reused`；现有 `tests/embedding_reuse.rs` 只覆盖末尾追加 |
| P1 | fingerprint 语义 | 按 entity 分组；payload 是否补齐 `source_row_id/chunk_index` 需与参考对齐或明确记录差异 | 断言同一 entity 的 entity/observation/relation 块指纹一致 |
| P2 | O(rows × chunks) | 一次分组 + owner 表；或让 `ChunkRecord` 带 `entity_id` | 大 fixture 的基准测试 |
| P2 | 嵌入批次 | 分批/按 entity 调用；写路径用 `spawn_blocking` | 大 vault 内存/延迟基准 |
| P2 | 校验 | 维度、空向量、计划值与实际写入量分别报告 | provider 返回错误维度的负例 |
| P3 | 行语义 | `split_long_section` 改为保留剩余行缩进（只丢首尾空行 + `rstrip`） | 从嵌套列表/代码块中间开始的块 |
| P3 | token 预算 | 按模型 tokenizer 计长，CJK 单独设预算 | CJK 长段落不被截断 |

注意：修改 chunk key 格式会导致已有索引一次性重嵌（除非做迁移）；应像 #1691 一样
把迁移和一次性代价写进变更记录。

---

## 9. 代码与证据索引

- 切块：
  - `src/search/chunking.rs:17,19`：900 / 120 常量
  - `:59`：`compose_row_source_text`
  - `:89-150`：`split_text_into_chunks`（阶段一 `:97-109`，阶段二 `:111-145`）
  - `:157-192`：`split_long_section`
  - `:194-214`：`split_by_char_window`
  - `:217-238`：`build_chunk_records`
  - `:241-263`：`entity_fingerprint`
- search row 构造：`src/search/index_rows.rs:120,163,204`
- 向量：
  - `src/indexing/service.rs:455`：`reindex_embeddings`
  - `:486`：`reindex_entity_embeddings`
  - `:603-706`：`build_embedding_rows`
  - `src/storage/store.rs:314`：`semantic_rows`
  - `:339`：`semantic_rows_for_entity`
  - `:1470`：`vector_embeddings`
  - `:1502`：`entity_vector_embeddings`
  - `:1540`：`replace_vector_index`
  - `:1555`：`replace_entity_vector_index`
- schema 注释：`src/storage/schema.rs:285`（“owning entity's complete chunk set”）；
  `docs/database-schema.md:345`（同一语义）
- 测试：
  - `tests/embedding_reuse.rs`（复用计数；只覆盖末尾追加）
  - `tests/vector_golden.rs`（golden 块文本与指纹长度）
  - `tests/golden/vector/chunks.json`（参考捕获：同一 entity 的各类块共享指纹）
- 参考实现（本机 basic-memory 0.24.0，uv 缓存）：
  - `basic_memory/repository/semantic_chunking.py:99`：`vector_chunk_key`
  - `:109`：`build_vector_chunk_records`
  - `:154`：`build_entity_fingerprint`
  - `:178`：`split_text_into_chunks`
  - `:230`：`_split_long_section`
  - `:281`：`_split_by_char_window`
  - `basic_memory/repository/semantic_vector_sync.py:988,1039`：per-entity 指纹与同步计划
