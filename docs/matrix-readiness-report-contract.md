---
title: Matrix Readiness Report Contract
docType: contract
scope: repo
status: active
authoritative: true
owner: worker
language: zh-CN
whenToUse:
  - 当你需要消费或维护 matrix_readiness CLI 输出时
  - 当 snapshot_builder 的 matrix-readiness report artifact 语义变化时
  - 当 Foundry、CLI 或 Edge adapter 需要解释 readiness blockers、findings 或 next_action 时
whenToUpdate:
  - 当 crates/solver-worker/src/readiness.rs 的 report schema、policy、blocker、finding 或 next_action 规则变化时
  - 当 crates/solver-worker/src/bin/matrix_readiness.rs 的 CLI contract 变化时
  - 当 snapshot_builder 暴露 matrix-readiness artifact 的方式变化时
checkPaths:
  - crates/solver-worker/src/diagonal.rs
  - crates/solver-core/src/validator.rs
  - crates/solver-core/src/productivity.rs
  - crates/solver-core/src/productivity/**
  - crates/solver-worker/src/preflight.rs
  - crates/solver-worker/src/preflight/**
  - crates/solver-worker/src/provider_volume.rs
  - crates/solver-worker/src/provider_geography.rs
  - crates/solver-worker/tests/productivity_preflight.rs
  - docs/matrix-readiness-report-contract.md
  - docs/provider-linking.md
  - crates/solver-worker/src/readiness.rs
  - crates/solver-worker/src/bin/matrix_readiness.rs
  - crates/solver-worker/src/bin/snapshot_builder.rs
  - crates/solver-worker/src/compiled_graph.rs
  - docs/lca-api-contract.md
  - docs/agents/repo-validation.md
  - docs/agents/repo-architecture.md
lastReviewedAt: 2026-12-15
lastReviewedCommit: 4a1904dab14b41cee732a91c63a682b206080907
lastReviewedNote: "Worker #304. Documented the distinct local selection evidence and explicit truncation semantics."
related:
  - AGENTS.md
  - .docpact/config.yaml
  - docs/provider-linking.md
  - docs/lca-api-contract.md
  - docs/agents/repo-validation.md
  - docs/agents/repo-architecture.md
---

# Matrix Readiness Report Contract

`matrix_readiness` 是 calculator 侧的 report/artifact contract，不是 Edge HTTP API contract。

当前暴露方式只有两类：

- CLI: `cargo run -p solver-worker --bin matrix_readiness -- --input <input.json> --out <report.json>`
- fresh `snapshot_builder` run 在 `report_dir` 下尝试写出的 `matrix-readiness-<snapshot_id>.json`

`snapshot_builder` 的本地 report 写入是 guarded optional artifact：默认会按 `SNAPSHOT_REPORT_RETENTION_DAYS` / `SNAPSHOT_REPORT_MAX_FILES` 清理 `reports/snapshot-coverage`，并在 `SNAPSHOT_REPORT_MODE=guarded` 且可用磁盘空间低于 `SNAPSHOT_REPORT_MIN_FREE_BYTES` 时跳过本地 report 写入。跳过本地文件不改变 matrix-readiness report schema，也不代表 snapshot artifact 或对象存储写入失败。

Edge、Foundry、CLI 或其他调用方可以消费 report 字段，但不应在外部复制 calculator 的 provider resolution、singular-risk、LCIA 或 UMFPACK readiness 判断逻辑。

Provider-link 的运行时决策顺序由 `docs/provider-linking.md` 维护。本文档只定义 matrix-readiness 如何消费 snapshot coverage、compiled graph 和 provider decisions；provider rule 顺序变化本身不改变 report schema，除非新增或删除 report 字段、blocker、finding 或 policy。

## 输入

输入 schema version 为 `matrix_readiness_input.v2`，核心字段为：

- `config`: snapshot build config；其中 `link_semantics_version`、`technosphere_boundary_policy`、`flow_identity_policy` 决定本次 closure 的显式合同。 `SnapshotBuildConfig` 现在还携带 `numerical_policy_version`（公开数值资格策略标记）与可选的 `scope_closure_binding`／`snapshot_build_contract_hash`。它们参与 snapshot 身份与复用判定，但不改变本报告的 schema、blocker、finding 或 policy 语义。
- `config.calculation_fingerprint` 记录 Worker 计算身份，用于快照复用；不改变 readiness 报告语义。
- `config` 的 `lcia_selection_policy` / `lcia_defaults_sha256` 记录非区域化默认因子选择；缺少地区或某类别未覆盖全部 Flow 不新增 blocker、finding 或报告字段。
- `coverage`: `snapshot_coverage.v3` report，同时提供中性 `residual_edges_total` / `a_balance_edges_written` 和 legacy input/provider 兼容计数。
- `payload`: `ModelSparseData` sparse payload。
- `compiled_graph`（可选）：fresh build 时包含以 `(Flow UUID, resolved version)` 标识的技术/报告流以及以 `(Flow UUID, resolved version, exchangeDirection)` 标识的基本流（additive `CompiledFlow.direction`）、`reference_ports`、`balance_resolutions`、`unresolved_balances`，以及兼容的 provider decision projection（含受控避免负荷候选标记 `accepted_avoided_burden_reference` / `rejected_opposite_sign_avoided_burden_reference`）。没有该字段时仍可验证 coverage/compute，但逐边解释证据会为空。
- `lcia_factor_coverage`（可选 additive `LciaFactorCoverageCounts`）：fresh build 启用 LCIA 且存在基本流观测时传入，用于区分致命覆盖缺陷（`unsupported_direction > 0`、`invalid > 0`）与正常无特征化因子基本流（`unmatched > 0`）。
- `policy`: provider write percentage、unmatched / unresolved provider 容忍度、singular risk、LCIA factor、factorization 和 negative LCIA anomaly 策略。

JSON 输入中的有限双精度数值必须保留写出时的浮点位。文件摘要用于确认原始输入，数值往返测试用于验证解码。两项校验分别执行。数值读取策略已进入计算身份，历史证据和旧报告仍按原身份解释。

## 请求根选择的本机证据

请求根筛选成功后，`snapshot_builder` 可在 `--report-dir` 生成独立的 `request-root-closure-<run UUID>.json`。外层版本为 `request_root_closure_diagnostic_file.v1`，内层为 `request_root_closure_diagnostics.v1`。报告在后续编译和 LCIA 覆盖校验之前写入。报告存在只说明已完成选择，不能证明已生成矩阵、得到得分或符合发布条件。若选择本身失败、关闭报告、空间不足或写入出错，可能没有文件。

- `pretrim_candidate_index` 指向裁剪前的候选位置，`selected_axis_index` 只指向选中的过程行，未保留时为空。两者均不能直接当成最终矩阵索引。源交换和合并后的净交换分别标识定位空间，后者不能代表完整的合并成员清单。
- 分开记录非根过程解析失败、Flow 版本不可解析以及供应决定。未给版本时不推定版本。仅在当前授权候选内统计可见参考口、符号合格过程、来源门禁接受过程和路由实际选中过程。未执行的检查可为空。隐式路由不计只因显式请求而补入的根。供应记录覆盖拒绝、多候选及筛除情况，不能当作全量成功边清单。
- 最多保留 64 项事件，每项最多 16 条候选，定位文本超过 128 字节时省略，文件至多 512 KiB。优先保留路由失败。`events_observed` 包含保留、隐藏和截断三部分，阶段数统计截断前的事件。每项另记隐藏与截断的参考口数。
- 仅在身份绑定吻合时列出公开状态 100 的过程标识，不输出私有过程身份、名称、正文或完整错误消息。复用本机空间与保留策略，Unix 上从创建时即限制为本人可读写。该文件不上传，不改变公共响应、供应分配、计算身份或数值门禁。

## 路由后净对角检查

此项适用于普通就绪检查、快照构建和证书级 Scope Closure。它在已有矩阵上汇总同一过程的有符号自供项 `A[i,i]`，计算 `M[i,i] = 1 - A[i,i]`。缺少自供项时 `A[i,i] = 0`。检查使用原始路由结果，保留负项、重复坐标的合计和既有绝对值计数。即使禁用因子分解或抽样，仍然执行。

- `M[i,i] <= singular_eps` 时产生 `m_non_positive_diagonal` 阻断项。任何风险豁免均不能清除这一项。例如自供为 1.5 时，净对角为 −0.5，矩阵可能可逆，仍须阻断。自供为 1 时，净对角为零。
- `M[i,i] > singular_eps` 且 `A[i,i] >= self_loop_cutoff` 时，保留正向近奇异的中风险处置。正常自耗如 0.00366 不触发这一项。
- 分摊前自供比例达到 1、路由权重小于 1 且净对角仍高于容差时，按已核实的交换证据单列 `raw_self_ratio_diluted`。单供应者正负项相抵不能据此推断为多供应分摊。
- `A[i,i] < 0` 且绝对值达到阈值时，净对角大于一。沿用现有大自环风险策略，单列 `signed_self_loop_magnitude`。普通负向交换本身不触发非正对角阻断。

输入未提供构建配置时采用奇异容差 1e−12 和自环阈值 0.999999。风险级别沿用 `low`、`medium`、`high`。诊断保留历史高风险约束。新覆盖信息和 `metrics.graph_readiness` 提供 `m_non_positive_diagonal_count`、`m_negative_diagonal_count` 和 `m_min_diagonal`。前项按容差计数，负值项只计严格小于零的对角。历史统计缺项保留未知。当前就绪判定始终检查实际供给矩阵。通用 LU 的结构检查、可分解性与计算资格分开记录。

每类 `details.processes` 最多保留 8 个可见过程样例，每例最多 8 个交换。分别报告总数、隐藏数、截断数和交换截断数。身份、版本、参考流、交换内部编号、原始自供比例、分摊权重和供应者数量来自可核实的图证据。没有图时保留矩阵索引和数值，不凭索引推导业务身份。私有过程和错位轴不得输出身份样例。存在多种可能的供应决定时，供应者数量留空。证书级诊断沿用 `matrix_readiness_` 前缀，只有唯一可见且可绑定的过程可以作为来源。诊断不修改原交换、供应者、分摊权重或已存结果。

## 可选的供给矩阵诊断

只有显式指定 `--preflight request.json` 才执行。使用独立且尚不存在的输出路径。原有命令和快照构建流程保持原行为。以下命令中第一条读取带真实覆盖信息且启用分解检查的 v2 输入，第二条读取只保留 `ModelSparseData` 的档案。每个请求分别绑定对应文件。

```bash
matrix_readiness --input input.json --preflight request.json --out extended.json
matrix_readiness --input sparse.json --sparse-only --preflight archive-request.json --out diagnostic.json
```

请求为 `matrix_preflight_request.v1`。以下示例中的摘要须替换为输入文件原始字节的 SHA-256 小写十六进制值，模型标识须与矩阵完全一致。需求用零基过程索引和有限正值表示，至少一项，索引唯一。近一容差取值为 [0, 1)，下游消费者门槛为正整数。禁止同时使用旧命令的策略覆盖选项。

```json
{
  "schema_version": "matrix_preflight_request.v1",
  "input_sha256": "<64 lowercase hex digits>",
  "model_version": "00000000-0000-4000-8000-000000000001",
  "policy": "strict",
  "near_one_tolerance": 1e-10,
  "demand": [[0, 1.0]],
  "high_exposure_min_consumers": 50
}
```

### 原始证据和可选输入

- `provider_inputs.units[]` 每项给出 `flow_id`、`flow_version`、`reference_unit`、`evidence_sha256`。调用方负责沿流属性和单位组核实参考单位。`provider_inputs.observations[]` 给出 `process_idx`、`process_id`、`process_version`、`evidence_sha256`、`annual_volume`。年量接受完整结构 `{"amount":500,"unit":"kg","period":"year"}`、完整年度字符串或 `@xml:lang` 与 `#text` 组成的对象或对象数组。多语言数量和同倍率单位须一致，保留括注。裸数字、缺失标志、无周期、未知单位、混入说明文字或数量冲突均不能用于比例分配。已选层级内逐项给出原因，见[供应者链接](provider-linking.md)。这些份额只用于比较。
- `node_evidence[]` 每项给出同样的过程索引、标识、版本和证据摘要，以及 `intrinsic` 和 `peer`。两项分别允许 `clean`、`finding`、`unchecked`。调用方保留独立检查原件。`possible_reversals[]` 只允许填写 `balance_index` 与 `evidence_sha256`。这些摘要用于溯源，程序不访问外部证据或推定其真实性。
- 提供图时检查过程轴、版本、原始量与方向、有符号参考基准、路由权重和有符号平衡项。按供应者、消费者、流版本、权重及重复次数核对分配与平衡记录。一个平衡项可能汇总多个原始交换，追溯时还须检查同方向、同位置等合并条件。有供给条目且没有平衡记录和已分配份额时，报告 `balance_provenance_complete=false`。只有稀疏档案时不接受依赖图的证据。有供给边但无供应决策时，单独报告 `decisions_available=false` 与 `provider_decisions_missing`，不能视作份额一致。分配与平衡项矛盾时拒绝输入。

### 如何读取结果

v2 报告增加 `preflight`，其独立版本为 `matrix_preflight_report.v1`。只读稀疏档案时直接返回该对象，无覆盖信息和总体就绪结论。两个模式都保存输入和请求的摘要。成功生成报告后仍须读取策略结果、求解状态和已有阻断项。

1. 以行为供应者、列为消费者的原始 T 为准，求解算子为 I − T。先按强连通分量计算谱半径界，再独立执行分解检查。分量保留成员、分量内原始条目索引和平衡项索引。上界达到 0.70 提醒，达到 0.80 则严格模式拒绝。收敛且下界至少为 1 时为 `nonproductive`。跨越 1、数值不可表示或未收敛的块保留 `unresolved`。近一标志单列。块内负项标记 `signed`，跨块负项也会阻止整图诊断求解。保留原始边和符号。被拒绝的算子单独报告原始 LU 探测结果。
2. 对可解的非负图使用块级 Perron 缩放和一次迭代精化。在原算子上检查正向与每个指标的转置分量后向误差，容差为 1e−13。正需求及非负右端的活动量下限为 −1e−12。有符号指标允许有符号伴随量。清单、指标或伴随右端的非零乘积下溢到零时，报告求解失败，保留失败环节。`diagnostic_solve.status` 区分 `rejected_operator`、`factorization_failed`、`solve_failed`、`verified`。
3. `productivity_policy_outcome` 为 `clear`、`warning` 或 `blocked`。严格模式将不受支持、未通过阈值或求解失败写入阻断项，`warn_only` 只增加警告。原有结构和数值阻断保持有效。权重差异、证据缺失及未解决选择单独报告，不会替换图或生成修复操作。
4. 下游计数排除自身并按可达消费者去重。每个指标按活动量与伴随量乘积的绝对值归一，留存前十、其余非零项数和各过程峰值。路径有重叠，份额不能当作独立排放贡献相加。达到下游门槛且两类检查明确通过才标记 `protected_hub`。本地证据异常与高触达同时成立才优先核查。仅同类异常给出提示，缺证据不推断缺陷。

## 输出

输出 schema version 为 `matrix_readiness_report.v2`，核心字段为：

- `status`: `passed` 或 `failed`。
- `next_action`: calculator 给调用方的粗粒度下一步建议。
- `metrics.provider_closure`: residual edge、written balance edge、unmatched/opposite-sign reference、multi-candidate unresolved 和 equal-fallback 统计；旧 input/provider 字段为兼容投影。
- `metrics.graph_readiness`: process/flow/impact scale、A/B/C/M nnz、reference/allocation closure、两个 legacy allocation compatibility 计数和 singular risk。
- `metrics.compute_stability`: factorization readiness、matrix validation report、sample unit solves、non-finite count 和 negative LCIA count。
- `balance_evidence`: 每条已闭合 residual 的 signed coefficient、reference coefficient、routing weight、activity requirement 和 closure residual。
- `unresolved_balances`: 每条未闭合 residual 的 dependent process、exchange、flow、coefficient、required reference sign 和候选计数。
- `provider_evidence`: 保留给旧调用方的候选/路由兼容投影；provider decision 同时携带 `flow_id` 与 `flow_version`，新调用方应优先消费 balance evidence。
- `findings` / `blockers`: machine-readable issue codes、severity、message 和 detail payload。

## Blockers

`blockers` 表示 gate 的硬失败，报告 `status` 会变为 `failed`。当前稳定 code 与默认触发条件如下：

| Code | 触发条件 | 默认处置方向 | Policy 是否可放宽 |
| --- | --- | --- | --- |
| `technosphere_boundary_policy_unsupported` | config 中 boundary policy 不是 `closed` / `open` / `cutoff` | 修正显式边界策略后重跑 | 否 |
| `provider_closure_write_pct_below_policy` | `closed` boundary 下 `coverage.matching.a_write_pct` 低于阈值，且未证实待平衡边集合为空 | 修复 signed-flow closure 后重跑 | 是，调整 `min_provider_write_pct` |
| `provider_closure_unmatched` | `closed` boundary 下未闭合 residual 超过容忍度 | 引入相反符号 reference port 或修复 flow identity 后重跑 | 是，调整 `max_unmatched_no_provider` |
| `provider_closure_reference_provider_missing` | legacy compiled graph 的实际 decision 仅存在 non-reference output candidate | 发布完整 reference Process 后重跑；新 signed-flow graph 通常由 `unresolved_balances` 直接解释 | 否 |
| `provider_closure_multi_unresolved` | `coverage.matching.matched_multi_unresolved` 超过 `policy.max_multi_unresolved`，默认 `0` | 修复多 provider 决策后重跑 | 是，调整 `max_multi_unresolved` |
| `provider_closure_equal_fallback` | 存在 equal fallback，且 `policy.allow_equal_fallback = false` | 补充 provider volume / evidence 或显式允许 fallback | 是，设置 `allow_equal_fallback` |

`provider_closure_multi_unresolved` 的逐边 `failure_reason` 可以是 `lineage_overlap_requires_binding`。它表示 exact-flow、opposite-sign candidates 中同时出现 Lifecycle Model result/component、同一 Model UUID 的不同 revision results，或同一 exact Model 的 alternative results，但当前 exact request root 没有唯一选中其中一个 resulting Process。这里的修复路径是选择 resulting Process root 或修复 Lifecycle Model 数据边界；request/schema 不支持通过 provider weights 覆盖该冲突。Readiness 不得把这种冲突降级为普通 equal/volume fallback；candidate evidence 应保留 Process/model exact identity、lineage relationships 与 rejection reason。
| `reference_normalization_not_closed` | quantitative reference 存在 missing 或 invalid 计数 | 修复 process reference 后重跑 | 否 |
| `allocation_fraction_invalid` | 除两个有界 legacy fallback 外，已声明 allocation 的 target、fraction 或 targetless shape 无法按 TIDAS target-aware 规则安全解析，因而产生 invalid 计数 | 修复 allocation target / fraction 声明后重跑 | 否 |
| `matrix_diagonal_invalid` | 自供坐标或数值、阈值不合法 | 核对实际矩阵与设置 | 否 |
| `m_non_positive_diagonal` | 路由后 M 的对角值小于或等于容差 | 核对精确过程、参考交换与归一化自供 | 否 |
| `singular_risk_metadata_invalid` | 风险级别不属于约定枚举 | 还原原始覆盖证据 | 否 |
| `signed_self_loop_magnitude` | 负自环达到绝对值阈值且未允许中风险 | 复核抵扣和自环依据 | 仅沿用中风险策略 |
| `raw_self_ratio_diluted` | 分摊前原始自供比例达到 1，分摊后净对角高于容差且未允许中风险 | 核查供应份额 | 仅沿用中风险策略 |
| `singular_risk_high` | singular risk 为 `high`，且 `allow_high_singular_risk = false` | 修复矩阵结构或人工确认风险 | 是，设置 `allow_high_singular_risk` |
| `singular_risk_medium` | generic readiness 中 singular risk 为 `medium`，且 `allow_medium_singular_risk = false` | 复核矩阵结构或人工确认风险 | 是，设置 `allow_medium_singular_risk`；证书级 Scope Closure 固定转为 warning |
| `lcia_factors_missing` | `require_lcia_factors = true` 且 `coverage.matrix_scale.c_nnz = 0` | 补齐 LCIA factors 后重跑 | 是，设置 `require_lcia_factors = false` |
| `lcia_factor_coverage_unsupported_direction` | `lcia_factor_coverage.unsupported_direction > 0`（存在缺失或非法方向的基本流交换） | 修复基本流 `exchangeDirection` 后重跑 | 否 |
| `lcia_factor_coverage_invalid_amount` | `lcia_factor_coverage.invalid > 0`（存在非有限或非法数量的基本流交换） | 修复基本流数量后重跑 | 否 |
| `factorization_not_ready` | `SolverService.prepare` 失败，包含结构校验或 UMFPACK factorization 失败 | 修复 compute stability 后重跑 | 否 |
| `sample_unit_solve_failed` | sample unit demand solve 对某个 process index 失败 | 修复 compute stability 后重跑 | 否 |
| `compute_non_finite_values` | sample solve 的 `x` / `g` / `h` 中存在 NaN 或 Infinity | 修复 compute stability 后重跑 | 否 |
| `negative_lcia_values` | sample solve 的 LCIA 输出低于 `-policy.negative_lcia_epsilon`，且 `negative_lcia_policy = blocker` | 复核 LCIA / matrix sign / inventory 数据后重跑 | 是，调整 `negative_lcia_policy` 或 `negative_lcia_epsilon` |

`closed` 是默认 policy。`open` / `cutoff` 会让 closure percentage、unmatched 和 multi-unresolved 不再成为 blocker，但不会删除证据；它们产生 warning，报告通常为 `passed` + `manual_review_warnings`。Equal-fallback、reference/allocation、singular、LCIA 和 compute blockers 不因 boundary policy 放宽。

上述默认值属于 generic `matrix_readiness` / snapshot diagnostic contract。Certificate-grade Scope Closure 的调用绑定固定为 `cutoff`，并通过已有 `scope_closure_binding` 显式启用 `allow_medium_singular_risk`：`medium` 按具体原因和完整计数进入 readiness/closure evidence，但不再单独阻断数值 snapshot 或证书；`high`、实际 factorization/sample solve 失败和非有限计算仍 fail closed。冻结输入若为 `closed` 或 `open`，Worker 在进入 scan/build 前以 `scope_closure_boundary_policy_must_be_cutoff` 拒绝；在 `cutoff` 下，closure percentage、unmatched provider 与 multi-unresolved 只保留为 warning/evidence。通用 CLI 仍可显式运行 `closed/open/cutoff`，并默认继续阻断 medium，因此本报告的三策略 schema 和历史可读性不变。

## Findings

**空分母的判定。** 当没有需要供应方匹配的边时，覆盖报告中的 `a_write_pct` 沿用兼容值 `0.0`。若编译图和覆盖统计的匹配、缺口及写入计数都为零，过程轴非空且与矩阵规模、归一化参考过程数和逐过程参考端口一致，同时没有技术矩阵项、供应决策、平衡分配或未解决余额，则不对空分母应用最低写入率。保留 `provider_closure_no_input_edges` 警告。缺少编译图、统计不一致、存在实际待平衡边时仍按原阈值判定。其他阻断项独立生效。

`findings` 表示非阻塞发现。存在 warning 但没有 blocker 时，报告仍可为 `passed`，但 `next_action` 会变为 `manual_review_warnings`。

| Code | Severity | 触发条件 |
| --- | --- | --- |
| `provider_closure_no_input_edges` | `warning` | snapshot 没有 input edges 可检查 provider closure |
| `technosphere_boundary_unresolved_permitted` | `warning` | `open` / `cutoff` 显式允许一个或多个 unresolved balance；details 保留 policy 和 evidence count |
| `signed_self_loop_magnitude`、`raw_self_ratio_diluted` | `warning` | 允许中风险时保留大负自环或分摊前自供的独立原因与有界样例 |
| `singular_risk_medium` | `warning` | policy 显式允许 medium singular risk；证书级 Scope Closure 固定采用该策略并保留对角线风险计数 |
| `singular_risk_observed` | `info` | singular risk level 不是 `low` / `medium` / `high` 中的已知值 |
| `biosphere_entries_missing` | `warning` | `coverage.matrix_scale.b_nnz = 0`，结果可能缺少环境流信息 |
| `lcia_factor_coverage_unmatched` | `info` | `lcia_factor_coverage.unmatched > 0` 且 `unsupported_direction == 0`、`invalid == 0`；正常无特征化因子基本流（如 `N2`）仅记入证据，不阻断 `publish_ready` |
| `matrix_validation_warning` | `warning` | factorization matrix validation 返回 near-singular warning |
| `negative_lcia_values` | `info` / `warning` | 出现 negative LCIA，但 `negative_lcia_policy` 配置为 `ignore` 或 `warning` |

`metrics.graph_readiness.allocation_fraction_missing_count` 继续作为 coverage 指标保留，但不会产生 blanket warning。allocation 容器未声明表示该 Process 的 quantitative reference 使用默认 allocation factor `1.0`，是合法状态。Legacy scalar `allocations.allocation = {}` 是唯一按 undeclared/factor `1.0` 处理的空声明；它同时计入 `metrics.graph_readiness.legacy_empty_allocation_as_undeclared_count`。空数组、`[{}]` 和其他 malformed empty shape 仍然无效。

单个 targetless full allocation 只有在 Process 有唯一 reference exchange、其有效 internal ID 等于 quantitative reference、且 fraction 为 canonical `100` 或 legacy string 精确 `"100%"` 时才推断为 factor `1.0`，并计入 `legacy_single_reference_target_inferred_count`。旧 `legacy_single_output_target_inferred_count` 仅为兼容字段。方向不参与该推断。

默认供应者规则 `split_by_process_volume` 在快照中记录 `provider_lineage_policy = volume-lineage-evidence-v2`，其他显式规则记录 `version-exact-lineage-gate-v1`。复核供应者选择时，应一起读取快照里的规则和策略版本。对年供应量的[显式缺失标志](provider-linking.md)，按照计算指纹对应的规则核实回退次数。

普通快照构建使用 `allocation_semantics_version = tidas-reference-allocation-v5`、`link_semantics_version = signed-flow-balance-v1` 和 `source_closure_policy = path-aware-bounded-frontier-v2`。构建配置、边界策略、Flow 身份策略和所用 Model 内容的摘要都参与 `source-fingerprint:v5`，用于判断能否复用构建结果。新计算直接使用已有快照时，Worker 校验其中的 `calculation_fingerprint`。默认供应者链接策略已纳入该指纹，旧指纹的快照须重新构建。[计算身份契约](scope-closure-contract.md#calculation-implementation-identity)

LCIA source dependency selection 与 C 共用 biosphere Flow UUID/version/direction 轴；off-axis factor 不进入 readiness 的 C、source blocker 或 provider 指标。

`provider_closure_reference_provider_missing` 只针对实际 input provider decision，不会因为 Process 中一个没有被 demand 的 co-product 本身而触发。其 `details.examples[]` 必须给出 consumer index / ID / version / name、`flow_id`、`flow_version`、candidate provider index / ID / process name、output exchange internal ID、是否为 reference output、normalized amount、allocation state 与 eligibility。它可以与通用的 `provider_closure_unmatched` 同时出现：前者解释“为什么没有合法 provider”，后者仍表达 coverage policy 失败。

## Next Action

`next_action` 是 calculator 给调用方的粗粒度下一步建议。生成时按 blocker 优先级短路：

| 条件 | `next_action` |
| --- | --- |
| 任一 blocker code 以 `provider_closure` 开头 | `repair_provider_closure_then_recheck` |
| 任一 blocker code 以 `factorization` 或 `compute` 开头 | `repair_compute_stability_then_recheck` |
| 任一 blocker code 以 `lcia` 开头 | `repair_lcia_factors_then_recheck` |
| 存在其他 blocker | `repair_graph_readiness_then_recheck` |
| 没有 blocker，但存在 warning finding | `manual_review_warnings` |
| 没有 blocker 且没有 warning finding | `publish_ready` |

调用方应把 `next_action` 当作路由提示，而不是唯一的判定来源；精确处置必须同时读取 `blockers[].code`、`findings[].code`、`severity` 和 `details`。

## Compute Sampling

Compute stability 当前按 `sample_solve_unit_limit` 采样 unit demand solve，默认上限为 `16`。

如果调用方验证的是指定目标 process，应在输入或命令参数中把采样范围配置到覆盖目标 process；否则 report 只能说明已采样 process 的 compute stability。
