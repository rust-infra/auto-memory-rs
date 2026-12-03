# 检索全流程教学（真实数据版）

> **这份文档怎么用**：用同一个查询走完三条检索通道（关键词 / 语义 / 混合），每一步都给出**真实数字**，
> 并附 fixture vault 上的完整场景清单。数据来源见文末。
>
> 配套阅读：[vector-pipeline-tutorial.md](vector-pipeline-tutorial.md)（向量是怎么算出来并落库的）。
>
> 🎬 **动画版**：交互页 [visuals/search-pipeline.html](visuals/search-pipeline.html)（7 步自动播放，可单步 / 暂停）；
> 贴到文档 / 聊天用 GIF：[visuals/search-pipeline.gif](visuals/search-pipeline.gif)（1180×1420，8.7 秒）；
> 投屏 / 上传视频平台用 MP4：[visuals/search-pipeline.mp4](visuals/search-pipeline.mp4)（H.264，8.5 秒）。
> 想一次看完向量化 + 检索 14 步：[visuals/pipeline-tutorial.mp4](visuals/pipeline-tutorial.mp4)（合并版，带章节标记）。带背景音的版本是 [visuals/pipeline-tutorial-music.mp4](visuals/pipeline-tutorial-music.mp4)。
> 要中文旁白讲解的用 [visuals/pipeline-tutorial-narrated.mp4](visuals/pipeline-tutorial-narrated.mp4)（2 分 29 秒，神经语音，每步按讲解长度展开）。

---

## 1. 三条通道，回答三个不同的问题

| 模式 | 命令 | 回答的问题 | 排序依据 |
|---|---|---|---|
| 关键词 | `search <q>` | "哪些行**含有这些词**" | `bm25()`（FTS5 内置） |
| 语义 | `search <q> --vector` | "哪些行**意思最接近**" | 余弦相似度 |
| 混合 | `search <q> --hybrid` | 两者取长补短 | `max + 0.3 × min` 融合 |
| 重排 | 加 `--reranker` | 对候选池做精排 | 交叉编码器（cross-encoder） |

---

## 2. 同一个查询，三条通道的真实结果

查询词：**`rust`**，项目 `oracle`，fixture vault。下面每个数字都是真跑出来的。§2 用真模型
（ONNX Runtime 1.29.0 + bge-small）；§4 的场景表用 0.24 捕获回放。两条来源的绝对分值会差
1e-5 量级（ONNX 的批处理不逐位可复现），排序与成员一致。

### 2.1 关键词（FTS）

```
auto-memory search rust --index DB --project oracle
```

| 分数 | 类型 | 标题 |
|---|---|---|
| **-2.269937** | entity | Frontmatter Demo |
| -1.788002 | entity | simple |
| -1.651127 | entity | Alpha Project |

⚠️ **分数是负数，而且越负越好**。这是 SQLite `bm25()` 的原样输出（内部按升序排），不是"相关度低"。
参考实现也这么透出，所以不要自作聪明取绝对值。

> 0.24.0 加入了 `cjk_grams` 列（#1294），它改变了 FTS5 的长度归一化，所以 bm25 的**绝对值**
> 比 0.23.2 的捕获整体变大。排序和结果集合没变；测试只钉排序、成员和 `matched_chunk`，
> 分数断言检查的是"负数、最优在前"这个不变量。

### 2.2 语义（vector）

```
auto-memory search rust --index DB --project oracle --vector
```

| 分数 | 类型 | 标题 |
|---|---|---|
| **0.689145** | entity | simple |
| 0.680406 | entity | Frontmatter Demo |
| 0.676754 | entity | Alpha Project |
| 0.613456 | entity | malformed-frontmatter |
| 0.598399 | entity | task-markers |
| 0.589813 | entity | Observations Demo |

语义通道捞回了 5 条关键词通道没找到的（malformed-frontmatter、task-markers、Observations Demo
等）——它们**没出现 "rust" 这个词**，但内容语境相关（离线、Rust 端口等）。

### 2.3 混合（hybrid）—— 融合算术可以手算

```
auto-memory search rust --index DB --project oracle --hybrid
```

融合公式（`src/search/vector.rs` 的 `fuse_hybrid`）：

```
score = max(fts_norm, vector) + 0.3 × min(fts_norm, vector)
```

其中 `fts_norm` 是把 bm25 **按本页最大绝对值归一化**到 `[0,1]`：本例最大 `|bm25| = 2.269937`。
这个分母只看**本次返回的文本通道命中**，所以没有文本命中的行走 `fts_norm = 0`。

| 标题 | fts_norm | vector | 手算 | 实际输出 |
|---|---|---|---|---|
| Frontmatter Demo | 2.269937 / 2.269937 = **1.000000** | 0.680406 | `1.0 + 0.3×0.680406` = **1.204122** | `1.204122` ✅ |
| simple | 1.788002 / 2.269937 = 0.787688 | 0.689145 | `0.787688 + 0.3×0.689145` = **0.994432** | `0.994432` ✅ |
| Alpha Project | 1.651127 / 2.269937 = 0.727389 | 0.676754 | `0.727389 + 0.3×0.676754` = **0.930415** | `0.930415` ✅ |
| task-markers | 没命中 → 0 | 0.598399 | `0.598399 + 0` = **0.598399** | `0.598399` ✅ |

三点值得记住：

1. **只命中一条通道也能上榜**——task-markers、Observations Demo 完全没被关键词命中，靠语义进来。
2. **两条通道都命中会额外加分**：simple 的语义分最高（0.689145），但融合后落到第二，
   因为 Frontmatter Demo 的 FTS 归一化分是满分。
3. **`max + bonus×min` 不是加权平均**：单通道强项不会被另一条通道的弱项拖下水。

### 2.4 重排（rerank）

```
auto-memory search rust --index DB --project oracle --vector --reranker --reranker-fixture FIX
```

重排用的是交叉编码器，分数尺度与余弦无关。要观察它，只需要知道两件事：
**重排会改变顺序**（下面的 `note` 例子把 simple 从第 3 升到第 1），而且
**重排后的分数不能跟向量分数互相比较**。

> ⚠️ `tests/golden/search/rerank-*.json` 是 0.23.2 时期的捕获，它记录的文档文本按旧的
> 每列表项一块切分。0.24.0 改了块文本（#1335），这些录制里的文档已经不存在，无法逐条回放。
> `tests/rerank_golden.rs` 现在断言重排页必须满足的性质（分数落在 `[0,1]`、按分数降序、
> 不超过一页），并用真实 ONNX 模型验证排序改变。

---

### 2.5 换个查询看：`note`（动画用的就是它）

上面用 `rust` 讲机理解耦；动画里换成 **`note`**，因为"查询词正好写在那一行里"这件事更好演示。
下面全是**真模型**跑出来的（ONNX Runtime 1.29.0 + bge-small-en-v1.5）：

| | 第 1 | 第 2 | 第 3 | 第 4 | 第 5 |
|---|---|---|---|---|---|
| 关键词通道（bm25） | Deep Note −1.387154 | empty −0.944408 | **simple −0.901082** | Unresolved Links −0.868309 | Wikilinks Demo −0.860297 |
| 语义通道（余弦） | **simple 0.733447** | Deep Note 0.709177 | Same Title 0.697478 | task-markers 0.686957 | 中文测试文档 0.686600 |
| 混合（融合后） | Deep Note 1.212753 | **simple 0.928324** | empty 0.880476 | task-markers 0.866953 | Frontmatter Demo 0.860603 |

**simple 为什么会被找到？** 看它自己的分块（`entity` 行只有两块）：

| 分块 | 相似度 | 内容 |
|---|---|---|
| `entity:7f443bba…:1` ← **entity 行的分数来自它** | **+0.733447** | `# Simple Note … A plain note without frontmatter … - [note] Created as a baseline fixture` |
| `entity:953a78ba…:0` | +0.713031 | `simple\n\noracle/notes/simple` |

融合算术（simple）：

```
fts_norm = |−0.901082| / |−1.387154| = 0.649590
score    = max(0.733447, 0.649590) + 0.3 × min(0.733447, 0.649590)
         = 0.733447 + 0.194871 = 0.928318     （实测 0.928324，差在 float32 舍入）
```

> ⚠️ **一个容易误读的地方**：`simple` 的 observation 行里那块 `observation:11` 相似度更高
> （**+0.725332**），但它属于**另一条搜索结果**（observation 行，id 11）。默认只搜
> `entity` 行，所以它不出现在结果里；显式加 `--entity-type observation` 就能看到它单独返回。
> **别把"某个块分高"直接当成"这一行分高"。**

## 3. 三条通道各自的机制

### 3.1 关键词通道（FTS5）

- 索引在 `search_index`（FTS5 虚拟表），可搜索列是 `title` / `content_stems` / `content_snippet` / `permalink`，其余列 `UNINDEXED`（存出来给结果用）。
- 分词器 `unicode61 tokenchars 0x2F`：`/` 算词字符，所以 `notes/simple` 是一个词。
- 前缀索引 `1,2,3,4`：`arch*` 这种前缀查询才快。
- 排序 `ORDER BY bm25(search_index)`。

### 3.2 语义通道（vector）

- **块级别打分，行级别聚合**：向量是按 chunk 存的，搜索时先算块相似度，再把同一行的块聚合成一个分数（`aggregate_matches`）。
- 候选上限：默认取 `DEFAULT_VECTOR_K = 100` 个块（上限 `MAX_VECTOR_K = 4096`）。
- `matched_chunk` 的填充规则：**短笔记（正文 ≤ 2000 字符）返回整篇正文，长笔记返回最多 5 个最佳块**（用 `---` 连接）。
- `--min-similarity` 可以砍掉低于阈值的行。
- **`total` 字段恒为 0**：向量通道不统计总数，翻页要看 `has_more`。

### 3.3 混合通道

见 §2.3 的算术。补充两点：

- FTS 分数先归一化（按本页最大绝对值），所以**同一批结果的相对分数才有意义**，跨查询不可比。
- 只有 FTS 命中的行，`matched_chunk` 会回退成 `content` 预览（`fallback_to_content`）。

---

## 4. 场景全集（fixture vault 上的检索用例）

`tests/golden/search/*.json` 有 32 个 0.23.2 时期的捕获用例，命令行取自
`tests/golden/manifest.json`。下表是在**当前构建**上逐条实跑的结果（语义用例回放 0.24 捕获）；
数量与榜首以实跑为准，0.24.0 带来的差异（额外的 malformed 文件、`cjk_grams` 的 bm25 尺度）
已经在表里体现。

| 场景 | 命令要点 | 结果数 | 榜首 |
|---|---|---|---|
| 基础关键词 | `search rust` | 3 | Frontmatter Demo |
| 大小写不敏感 | `search RUST` | 3 | Frontmatter Demo |
| 短语查询 | `search '"source of truth"'` | 1 | Frontmatter Demo |
| 布尔查询 | `search 'rust AND architecture'` | 1 | Frontmatter Demo |
| 前缀查询 | `search 'arch*'` | 2 | Beta Project |
| 中文 | `search 测试` | 1 | 中文测试文档 |
| 无结果（**陷阱，见 FAQ**） | `search zzzz-not-present` | 10（共 16） | Deep Note |
| 标题过滤 | `--title Alpha` | 1 | Alpha Project |
| permalink 过滤（**陷阱，见 FAQ**） | `--permalink 'projects/*'` | 0 | – |
| 标签过滤 | `--tag rust` | 1 | Frontmatter Demo |
| 类型过滤 | `--type project` | 2 | Beta Project |
| 类别过滤（**隐式收窄到 observation**） | `search rust --category decision` | 1 | decision: Alpha uses… |
| 行类型过滤 | `--entity-type observation --category decision` | 4 | decision: Alpha uses… |
| 行类型过滤 | `search alpha --entity-type relation` | 6 | simple -> Alpha Project |
| 状态过滤 | `--status archived` | 1 | Beta Project |
| 元数据过滤 | `--meta status=active` | 2 | Alpha Project |
| 时间过滤 | `search rust --after_date 2026-09-01` | 2 | simple |
| 时间过滤（未来） | `--after_date 2030-01-01` | 0 | – |
| 分页 | `search note --page 2 --page-size 2` | 2（共 16） | simple |
| 语义 | `--vector` + 查询 `local index` | 10 | Deep Note |
| 语义 + 过滤器 | `--vector` + `--type note` | 7 | simple |
| 语义 + 行类型 | `search rust --vector --entity-type observation` | 3 | decision: Alpha uses… |
| 混合 | `--hybrid` + `rust` | 10 | Frontmatter Demo |
| 混合 + 类别 | `--hybrid --category decision` + `rust` | 1 | decision: Alpha uses… |
| 混合 + 类型 | `--hybrid --type project` + `rust` | 2 | Alpha Project |
| 重排 | `--vector --reranker`（3 个用例） | 10 | simple |
| 重排（混合） | `--hybrid --reranker` | 10 | simple |

两处容易踩的坑写进了表里：语义检索仍然**要求 query**，所以"混合 + 类别/类型"这些用例也要
带查询词（只用过滤器时 `--hybrid` 会报 "semantic search requires a query"）；`--permalink`
的 glob 不带项目前缀时匹配不到生成型 permalink。

**过滤器组合的原则**：`--category` 存在且没写 `--entity-type` 时，默认收窄为 `observation` 行
（`search::default_entity_types`）；否则默认只搜 `entity` 行。

---

## 5. 常见误解 FAQ

**Q：为什么 bm25 分数是负的？**
A：SQLite `bm25()` 就返回负数，越负越相关；排序按升序。参考实现原样透出。

**Q：为什么向量/混合结果的 `total` 是 0？**
A：向量通道不做总数统计。只看 `results` 和 `has_more`，别用 `total` 判断"没有结果"。

**Q：搜一个不存在的词，怎么反而返回了一整页？**
A：如果查询里含 `-` 或 `not`，FTS5 会把它当布尔算子。实测：

```
search zzzz            -> 0 条
search zzzz-not-present -> 10 条（共 16，整页）   ← 陷阱
search zzzz not present -> 10 条（共 16，整页）   ← 陷阱
search zzzz-notaa-presentt -> 0 条（没有 not 这个词就正常）
```

这个行为和参考实现一致（golden 里就是这么捕获的），但对用户很反直觉。**想搜带 `-` 的词就加引号**。

**Q：为什么 `--permalink 'projects/*'` 一条都搜不到？**
A：因为生成的 permalink 带**项目前缀**——实际值是 `oracle/projects/alpha`。实测：

```
--permalink 'projects/*'        -> 0 条
--permalink 'oracle/projects/*' -> 2 条（Alpha Project、Beta Project）
```

显式写在 frontmatter 里的 permalink（如 `notes/frontmatter-note`）**没有**前缀，所以那一类要按原样匹配。

**Q：为什么刚写的笔记搜不到（关键词能搜到、语义搜不到）？**
A：向量要另跑 `reindex --embeddings`。见 [vector-pipeline-tutorial.md](vector-pipeline-tutorial.md) §1.2。

**Q：混合检索会不会把关键词结果挤掉？**
A：不会。融合是 `max + 0.3×min`，单通道命中的行至少拿到自己那条通道的分数，只是没有额外加成。

**Q：重排能只用来排序、不改分数吗？**
A：不能，重排分数是另一套尺度（交叉编码器），跟向量/融合分不可比。

---

## 6. 复现

```bash
DB=/tmp/demo.db; V=tests/fixtures/vault
FIX=tests/golden/vector/embeddings-0.24.json

auto-memory reindex --full --vault $V --index $DB --project oracle
auto-memory reindex --embeddings --vault $V --index $DB --project oracle --embedding-fixture $FIX

auto-memory search rust --index $DB --project oracle                     # FTS
auto-memory search rust --index $DB --project oracle --vector --embedding-fixture $FIX
auto-memory search rust --index $DB --project oracle --hybrid --embedding-fixture $FIX
```

> `--embedding-fixture` 会把捕获的向量当"模型"用，所以离线也能复现出同样的分数。
> 要用 0.24 的块形状复现，就得配 `embeddings-0.24.json`；`embeddings-reference.json` 是
> 0.23.2 语料，它按旧的每列表项一块切分，对不上的块会回放成零向量。

§2.5 的 `note` 数字用的是**真模型**（ONNX Runtime **1.29.0** + 本地 bge-small 缓存），
命令与上面相同，只是不加 `--embedding-fixture`：

```bash
auto-memory search note --index $DB --project oracle --vector \
    --onnx-runtime /path/to/libonnxruntime.1.29.0.dylib --page-size 7
```

> 版本要对齐：绑定编译到 ORT API 24，仓库统一用 1.29.0（参考捕获也是这版）。用 1.30 的
> Homebrew bottle 会在建 session 时失败。

---

## 7. 数据从哪来

| 数据 | 文件 |
|---|---|
| 32 个检索用例（含 argv 与结果） | `tests/golden/search/*.json`、`tests/golden/manifest.json` |
| 0.24 块形状的捕获（`rust`、`local index`） | `tests/golden/vector/embeddings-0.24.json` |
| 0.23.2 的块与向量语料 | `tests/golden/vector/{chunks,embeddings-reference}.json` |
| 融合公式与常量 | `src/search/vector.rs`（`FUSION_BONUS = 0.3`、`FTS_GATE_THRESHOLD`、`DEFAULT_VECTOR_K = 100`） |
| FTS 查询构造与松弛重试 | `src/search/query.rs`、`src/search/relaxation.rs` |

§2 与 §4 的数字是在当前构建上实跑得到的（§2 用真模型，§4 用 0.24 捕获）。0.23.2 的捕获
仍然是独立的对照：排序、成员和 `matched_chunk` 由它逐条钉住；只是 bm25 的绝对值和 entity
块文本因为 0.24.0 的改动不再逐字相同，原因见 `docs/alignment-0.24.md`。

## 8. 相关文档

| 想知道 | 看这里 |
|---|---|
| 向量怎么算出来、怎么落库 | [vector-pipeline-tutorial.md](vector-pipeline-tutorial.md) |
| 检索行为契约（参数、分页、过滤器） | [search-spec.md](../specs/search-spec.md) |
| 术语（bm25 / matched_chunk / entity_types …） | [glossary.md](glossary.md) |
