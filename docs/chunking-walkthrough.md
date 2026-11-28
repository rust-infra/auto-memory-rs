# 切块是怎么发生的：跟着一个例子走

> 配套阅读：[vector-pipeline-tutorial.md](vector-pipeline-tutorial.md) §2.3。
>
> 代码：`src/search/chunking.rs`。行为对齐参考实现 0.24.0 的 #1335 与 #1691，
> 差异见 [alignment-0.24.md](alignment-0.24.md)。
>
> 先记住四句话：
>
> 1. **markdown 标题**（`#` 到 `######`，后面跟空白）是唯一的段落边界；列表项不是。
> 2. 一个 section 超过 900 字符时，先按**行**边界拆；只有单行本身超长才退回字符窗口（900/120）。
> 3. 短 section 会合并在同一个 chunk 里，直到再加一段就超过 900 字符。
> 4. 块键是内容寻址的 `type:source_hash:index`，所以改动一段文字只影响它自己那一块。

## 1. 示例文档

假设一篇笔记拼出的 embedding source text 是这样的（`compose_row_source_text()` 把
title、permalink、正文用空行连接）：

```markdown
示例标题

projects/demo

# 开场
[A：96 字正文]

## 中段
[B：296 字正文]

- 第一条 bullet
- 第二条 bullet

## 长段
[D：96 字正文]

[E：1000 字正文（5 行，每行 200 字），行间没有空行]

- 最后一条 bullet
```

方括号里的 `A/B/C/D/E` 是长度标记，不是文件里的真实文字。正文用重复字母构造，实际长度与
标记一致。

## 2. 第一遍：先切 section

函数逐行扫描。只有遇到标题时，它才结束前一个 section，并把标题行放进新 section。
列表项、空行、普通段落都不会触发切分。

| Section | 内容 | 长度 |
|---|---|---:|
| S1 | `示例标题` + 空行 + `projects/demo` | 19 |
| S2 | `# 开场` + A | 101 |
| S3 | `## 中段` + B + 两条 bullet | 329 |
| S4 | `## 长段` + D + E 的 5 行 + 最后一条 bullet | 1123 |

请注意：

- **两条 bullet 没有切开 S3。** 这是 #1335 的核心变化：旧实现让每个列表项独立成块，
  于是每条 fact 都会在 entity 向量里复制一份；而每条 fact 本来就已经由 observation 行
  单独向量化了。正文现在把 bullet 打包进同一个 chunk。
- 第一行是普通文字，空行不切分，所以 title 与 permalink 留在同一个 section 里。
- 每遇到一个标题就开新 section，即使上一段还远没到 900 字符。
- 最后一个 bullet 属于 S4，因为它前面没有标题。
- 只有 S4 超过 900 字符。它不在 sectioning 阶段被切开，而是在第二遍按行拆成两个 chunk。

## 3. 第二遍：合并和输出 chunk

```text
S1  普通文本
     -> current = S1

S2  以标题开头
     -> 先输出 current（S1）
     -> current = S2

S3  以标题开头
     -> 先输出 current（S2）
     -> 未超 900，current = S3

S4  以标题开头
     -> 先输出 current（S3）
     -> S4 = 1123 > 900
     -> current 为空，直接 split_long_section(S4)

结束
     -> current 为空，不需要再输出
```

`split_long_section()` 按行装桶：标题与 D 一起进第一个桶，E 的 5 行依次尝试并入，
桶满就开下一个桶，最后一行 bullet 并入第二个桶。E 的每一行都只有 200 字符，所以
**没有任何一行被切成两半**。

最终得到 5 个 chunk：

| Chunk | 内容 | 长度 |
|---:|---|---:|
| 1 | title + permalink | 19 |
| 2 | `# 开场` + A | 101 |
| 3 | `## 中段` + B + 两条 bullet | 329 |
| 4 | `## 长段` + D + E 的前 3 行 | 706 |
| 5 | E 的后 2 行 + 最后一条 bullet | 416 |

## 4. 只看条件，不看代码

| 遇到什么 | 函数怎么处理 |
|---|---|
| 标题行（`#`…`######` + 空白） | 先输出 current，再让这个 section 成为新 current |
| 普通段落 / 列表项 | 尝试并入 current |
| 并入后不超过 900 | 继续累积 |
| 并入后超过 900 | 先输出 current，再以该段开始新 current |
| section 本身超过 900 | 走 `split_long_section()`：按行装进 900 的预算 |
| 单行本身超过 900 | 退回字符窗口：每 900 字符一块，相邻窗口重叠 120 |
| 块尾有空行 | 去掉；块文本要参与哈希，分隔符不能混进来 |
| 输入为空或全空白 | 直接返回空数组 |

优先级只有一层，其余是顺序判断：

```text
遇到标题
  -> flush current

否则 section > 900
  -> flush current, split_long_section(section)

否则普通 prose
  -> 尝试合并到 current
```

长度计算的是 **Unicode 字符数**，不是 UTF-8 字节数。

列表项不切分，但**不改变**它的内容：超长 section 按行拆时，一条 bullet 仍是一整行，
不会被切成两半。只有单独一行超过 900 字符时才会进入字符窗口。

## 5. 为什么不按列表项切

```
解析 Markdown
  -> observation / relation 在 search_index 中各自拥有独立 row
  -> entity row 仍然包含整篇 notes body
  -> 每一条 fact 已经由 observation row 独立向量化
```

| 来源 | chunking 前已经是什么 | 送给 chunking 的文本 |
|---|---|---|
| entity | 一篇笔记一个 row；正文包含整段 body | title + permalink + 完整 body |
| observation | 一条 observation 已经是一个独立 row | 合成的 title + permalink + category + content |
| relation | 一条 relation 已经是一个独立 row | 合成的 title + permalink + relation_type |

旧实现让 entity body 里的每条 bullet 独立成 chunk，本意是让单条 fact 有自己的 retrieval
vector。但那条 fact 的向量已经由 observation row 提供，entity 侧再切一次只会让同一句话
以第二个近乎重复的向量出现，既浪费存储又干扰排序。0.24.0 的 #1335 因此把 entity 侧
的边界换成了标题和大小预算。

`split_text_into_chunks(text: &str)` 没有 `item_type` 参数，它看不到行类型，只看到文字。
分块规则对所有行一致；差异只来自 `compose_row_source_text()` 拼出的文本。

## 6. 字段什么时候会独立成 chunk

`title`、`permalink`、`category`、`content` 都只是字段，不是 chunk 类型。
`compose_row_source_text()` 把它们用空行连接起来：

```text
title

permalink

category

content
```

切块时 `split_text_into_chunks()` 看不到字段名，只能看到文字和空行。

- 整段不超过 900 字符时，字段通常合并在同一个 chunk。
- 正文里有标题时，标题会强制开新 chunk，于是**前缀字段很容易自成一个 chunk**：
  上例的 chunk 1 就是 title + permalink，只因为下一个 section 以标题开头。
- 如果某个字段本身就超过 900 字符，它会进入字符窗口，而不是独占一个完整的 chunk。

## 7. 这个例子触碰不到的两种情况

### 7.1 空输入

```text
split_text_into_chunks("") -> []
```

空输入在 sectioning 之前就返回，不会和正常文档出现在同一次执行里。

### 7.2 只有标题、没有正文

```text
"# A\n\n# B" -> ["# A", "# B"]
```

第二个标题会 flush 第一个 section，末尾再 flush 一次。两个块都非空，所以都保留。

## 8. 块键与复用

切完块后，每条记录带两个键（`src/search/chunking.rs` 的 `build_chunk_records`）：

| 字段 | 值 | 作用 |
|---|---|---|
| `row_key` | `type:id`，如 `entity:10` | 块属于哪一条搜索结果行 |
| `source_hash` | `SHA-256(块文本)` | 复用判据 |
| `chunk_key` | `type:source_hash:index`，如 `entity:9f3c…:0` | 在向量表里唯一标识这个块 |

`chunk_key` 不再包含行 id（0.24.0 #1691）。原因在增量：写一篇笔记会删除并重建它的
search row，行 id 因此变化，而文本没变。旧键 `type:id:index` 让每个块都对不上，
一次编辑就把整篇笔记重新 embedding。改成内容寻址后，只有文本真的变了的块会重算。

`index` 是同一行内块的序号，用来区分一行里文本完全相同的两块。

`entity_fingerprint` 是一行名下所有块的 `(chunk_key, source_hash)` 排序后一起哈希，
用来一眼判断这行的向量是否过期。

## 9. 对应自动化测试

`src/search/chunking.rs` 的 12 个单元测试，一个规则至少一个用例：

| 测试 | 钉住的规则 |
|---|---|
| `bullets_are_not_chunk_boundaries` | 列表项不切分 |
| `a_heading_starts_a_new_chunk` | 标题强制开新块 |
| `an_oversized_section_breaks_at_line_boundaries` | 超长 section 按行拆，单行不被截断 |
| `a_single_line_over_the_budget_falls_back_to_a_window` | 单行超长时走 900/120 字符窗口 |
| `a_chunk_carries_no_trailing_blank_lines` | 块尾空行被去掉 |
| `branch_tour_empty_input_returns_no_chunks` | 空输入与纯空白输入 |
| `branch_tour_long_section_flushes_current_chunk` | 长 section 前已有 current 时先 flush |
| `branch_tour_boundary_classification_edges` | 标题分类器的边界输入（`#title`、`#######`） |
| `branch_tour_walkthrough_example` | 三个标题 + 列表项的块形状 |
| `chunk_keys_are_content_addressed_and_name_their_row` | `chunk_key` 与 `row_key` 的职责分离 |
| `an_unchanged_note_keeps_its_chunk_keys_across_a_rebuild` | 重建后文本未变则键不变 |
| `fingerprint_is_order_independent` | 指纹与块顺序无关 |

运行：

```bash
cargo test -p auto-memory-rs --lib search::chunking::tests::
```

分支覆盖率：

```bash
cargo llvm-cov --lib --branch --summary-only -- search::chunking
```

在本文这次测量中，`search/chunking.rs` 的 branch coverage 为 **73.08%**（52 个分支，
14 个未覆盖），region 92.41%、function 94.59%、line 93.61%。未覆盖的部分：

- `compose_row_source_text()` 里 observation 与 relation 两个分支：单元测试只构造了
  entity 行，这两种行的组装由集成测试和 golden 覆盖，不在 `--lib` 的统计里。
- `split_long_section()` 前已有的 `current` 不为空的分支（`current_chunk` 已被 flush
  之后又遇到超长 section）：现有用例里超长 section 都紧跟标题，所以走的是空 current。
- 字符窗口对空段落返回空数组的防御分支：调用方已经保证输入非空。
