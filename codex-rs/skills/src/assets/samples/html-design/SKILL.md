---
name: html-design
description: Generate or improve HTML pages, reports, dashboards, tools and prototypes; review existing pages or adapt supplied design references.
version: 2.6.1
---

# HTML design

Produce readable, task-shaped pages with honest data and working controls. This is a general-purpose skill; finance is one common audience.

## Authority and loading

This entrypoint and the selected workflow are authoritative. This runtime package contains only current references, reusable examples and required tools. Historical catalogs and development previews are archived outside the skill; they are not prerequisites. Read supporting references only for an actual design need.

Read one starting workflow:

| Request | Workflow |
| --- | --- |
| Report, analytical document, data summary | [Report](references/report-workflow.md) |
| Dashboard, app, tool, component, prototype | [Application](references/application-workflow.md) |
| Marketing, brand, portfolio, editorial feature | [Communication](references/communication-workflow.md) |
| Review, redesign, learn from a reference | [Review](references/review-workflow.md) |

Do not load the entire catalog. Privately choose audience, main task, focal point, section order and useful interactions, then build. Ask only if a material ambiguity prevents progress; no routine blueprint approval.

## Default visual styles

Priority: explicit user/reference direction, existing brand or report series, then the defaults below. Use defaults directly when direction is unspecified; no theme selection question, catalog scan or rotation. Review/redesign inherits the target, and components inherit their parent.

| Page type | Default treatment | Background / surface | Text / primary / secondary accent |
| --- | --- | --- | --- |
| Data report | Navy title band, light body; compact tables, tags and restrained rules | #F5F7FA / #FFFFFF | #20272C / #245EC7 / #0F766E |
| Dashboard / tool | Neutral workspace; dense rows and persistent controls | #F3F5F7 / #FFFFFF | #20272C / #0F766E / #245EC7 |
| Marketing / brand | Light subject-led page; clear typography and real subject media | #FFFFFF / #F3F6F5 | #20272C / #0F766E / #245EC7 |
| Reading-led editorial | Pale blue title band, white reading body; shared reading container | #FAFAFA / #FFFFFF | #29272D / #873B59 / #245EC7 |

Use [default styles](references/default-styles.md) for ready-to-inline tokens, tags and typography. Read it only when applying a default. Neutral surfaces occupy most of the body; colour establishes the page header, navigation, data series and selected emphasis. Warning, risk and financial direction remain separate semantic roles. A whole-page dark theme requires the brief or existing environment to call for it; a local navy header is part of the light-report default.

For a standalone data report without an established design, visibly group title and date/scope in a navy header (#17324D background, #FFFFFF title, #DCE7F2 metadata). Reading-led reports/editorial use a pale blue header (#EAF1FA background, #163651 title, #425E79 metadata). Keep the body light; an existing executive summary may use one subtle tinted region. These are ordinary static surfaces, independent of optional background effects. Match the header to its owning content column, allow natural wrapping, and give links/focus/tags explicit readable colours. User/brand/series direction takes priority; embedded fragments inherit their host, explicit plain/white layouts stay plain, and print uses white backgrounds with dark text. Do not add a hero to every section or tool screen.

## Minimum composition and typography

These defaults are sufficient for a first pass even when only this entrypoint is available. The user's direction, established series and host design system take priority; references supply implementation detail, not additional review loops.

- Choose form from content: comparable entities use compact rows/tables; expand selected complex subjects; short facts stay inline rather than becoming separate metric cards. Overviews help compare/navigate; detail adds evidence and explanation. Avoid repeating the same facts at full length in both.
- Put the reader's main question/conclusion first, followed by its strongest evidence. A source count or processing statistic is not a default headline KPI. Keep writing instructions such as "conclusion first, evidence next" out of the delivered copy.
- Use a small set of text roles. For a Chinese data report, start with title 30px, section 22px, subheading/entity 18px, body 16px/1.75, table 14px/1.5, supporting text 13px/1.6 and key values 30-36px. Adjust for content, available space and the host's scale; do not shrink primary information into footnotes or invent many half-pixel sizes. Use real subheadings and short paragraphs for distinct topics.
- Default simplified-Chinese report font stack: "PingFang SC", "Microsoft YaHei", "Noto Sans CJK SC", "Noto Sans SC", system-ui, sans-serif. Use regular text and selective emphasis; do not rely on subtle weight differences existing on every device. Keep body letter spacing zero. Use the appropriate language/brand fonts elsewhere, paired numeric precision/units/alignment, and tabular numerals when supported. Charts should follow the owning text style unless explicitly overridden. See [typography](references/typography.md) when adapting these defaults.
- Give headline metrics, prose and data an explicit owning container; retain intentional reading columns and wide figures. Pair foreground and background for each tag/surface variant, including dark regions; do not combine a dark-region text override with an unrelated light default background.
- Long reports need reachable chapter navigation with stable heading IDs and a current-location cue; short reports may use simple anchors. Converted numeric footnotes link to their actual source rows, with a useful return path. These are links built from the resolved on-disk footnotes, never from chat-only data-refId tags; the provenance instructions below remain authoritative.
- Choose navigation from the report container's actual width/height, the space needed by its content, and the directory's count, label lengths and hierarchy. Device names and screen width do not determine placement. Prefer a side TOC for substantial directories when content still fits; otherwise a compact top row for a few short links or a labelled disclosure for a larger directory. Adapt when a side panel is resized or enters/exits full screen, without reloading or replacing content. For long reports, top navigation defaults to position: sticky in the actual reading scroll region: keep the compact link bar or disclosure control reachable after the header scrolls away, below any real host bar. Bound the expanded list; collapse it rather than pinning a tall directory over the body. Use normal flow for very short windows, print or unsupported sticky behavior. Keep offsets tied to actual sticky obstruction and track the owning scroll region. See [report navigation](references/report-navigation.md) for the reusable example and fallbacks. App navigation inherits its host; short articles/marketing pages do not require a report TOC.
- Preserve dates, units, intervals, missing observations and event stages when turning text into graphics. Order timelines by a stated time/stage basis and distinguish completed from upcoming events. Flag upstream inconsistencies rather than inventing corrections or silently dropping context. Tables with usable histories retain dated trend access; a decorative bar is not a substitute for a meaningful comparison.

## Shared decisions

- Preserve existing conventions and user edits. Recurring outputs reuse successful layout, navigation, palette and vocabulary. Change these for the task or user, never just to make consecutive outputs different.
- Put the main conclusion/task first. Distinguish evidence from reference detail through position, size, weight and spacing. Keep concise conclusions next to evidence.
- Preserve facts, units, periods, provenance and qualifications. Derive labels only from supplied assessments or a stated calculation. Never invent risks, confidence levels, trends or numbers. Provenance has its own form in HTML — see [Provenance in HTML](#provenance-in-html).
- Data-rich HTML reports are visual-first: supplied usable time series must normally be drawn, including a trend column for table rows with history. Major temporal comparisons use full charts; rankings, compositions and two-dimensional matrices use appropriate bars, stacked charts or heatmaps. Prose interprets the graphics and tables retain precision. Apply the coverage rules in [data display](references/data-display.md); existing prose or one token chart does not satisfy coverage of the other datasets.
- Full-size browser-report charts (lines, bars, heatmaps and similar data graphics) default to the bundled ECharts engine. Before creating them, read [interactive chart instructions](references/interactive-charts.md), write strict JSON configuration, then run `node <skill>/scripts/inline-charts.mjs <report.html>` once to embed the engine. Support value inspection on hover/touch, applicable series toggles, resizing and zoom for long histories. Do not hand-estimate SVG coordinates for full charts. Inline SVG mini trends remain suitable; derive points, any axis ticks and zero lines from one shared value-to-coordinate mapping, and labels from the same data. Existing applications retain their equivalent chart engine.
- Chart configuration blocks are strict JSON, not executable ECharts JavaScript: no functions, arrow callbacks, comments, undefined or trailing commas. Precompute conditional colours as per-point itemStyle values; callbacks belong only in the shared runtime. Never use eval to interpret chart configuration. The fixed validator checks every chart block before delivery.
- Use concise semantic tags for meaningful categories: normally 1-3 per entity, 2-6 Chinese characters or a short phrase. Place beside names, in status columns and decision lists; retain reasons nearby. Reuse semantic colours and explicit text.
- Let the owning container manage width. Same-column report prose normally uses the available content width without an independent paragraph cap; reading-led sections may constrain a shared reading container. Mixed pages may combine reading, data and multi-column sections deliberately. Do not globally replace ch with percentages or force all elements to equal widths. See [layout boundaries](references/layout-boundaries.md) when choosing a layout or repairing sizing.
- Use stable responsive layouts, readable controls and restrained framing; retain intentional component nesting and existing design conventions when needed.
- Standalone HTML handed over as a file defaults to single-file sharing: inline required CSS/JS and image bytes (image data URIs or self-contained inline SVG). This includes picture/srcset candidates, CSS backgrounds and SVG image references; do not leave machine-local paths, loose relative assets, localhost services or saved blob URLs. Read actual image files programmatically; never invent base64 or silently replace an unavailable image. Use a complete relative-assets bundle or online URLs only when that delivery form is intended and stated; existing apps retain their build conventions. See [image delivery](references/image-delivery.md) when using images. No token exports, design logs, score stamps or remote fonts by default.
- Hex/rgb colour tokens suffice for old WebViews. Add OKLCH only when useful, behind a supported-feature guard with fallback. Do not duplicate all colours just for compliance.
- Follow the user's established financial colour convention consistently and include signs/text. For Chinese-facing reports without a convention, use red-up/green-down with a legend. Do not silently invert adjacent markets. Risk colours are a separate vocabulary.
- Implement reachable states only: links need hover/focus, async controls need loading/error, toggles need selection. Static tags are not buttons. No mandatory eight-state demo.
- For stateful controls, purposeful feedback or atmospheric treatment, read only the relevant guide: [interaction and states](references/interaction-and-states.md), [microinteractions](references/microinteractions.md), [motion](references/motion.md), or [ambient backgrounds](references/ambient-motion.md). These are optional recipes; the selected workflow and content needs remain authoritative.
- Content remains visible without optional animation. Support keyboard, touch and reduced motion. Ambient effects/reveals are optional and chosen for the page.

## Provenance in HTML

When using the platform's traceability pipeline, read the final on-disk report `.md` before building or revising its HTML; do not substitute pre-transform conversation content. In that pipeline, chat tags (`<a class="chat_link_a" data-refId="…">…</a>`) are converted to `[N]` footnotes and a system-generated `数据来源` appendix and 免责声明. Preserve each footnote's association with its evidence. Carry over all source-appendix rows in their original order, preserving the text of every row verbatim; do not omit, rewrite, fabricate, or add any source rows. Retain the supplied disclaimer verbatim at the end, with the source appendix before it. Layout may change; provenance and legal text must not be omitted or invented. If this pipeline is required but its final file is missing, report the missing input instead of bypassing it.

Outside that pipeline, use the actual supplied source: structured tool data, JSON, spreadsheets, documents, user-provided text or an existing page. A Markdown intermediate is not required. Preserve supplied citations, qualifications and legal text; add institution, date, period, unit or scope when known and relevant. Do not fabricate a source appendix or disclaimer for inputs that have none. State material source gaps. These rules apply to reports, fragments and charts alike. Delivered HTML must contain no unresolved `data-refId` chat tags.

Never copy the chat tags into HTML, never rewrite them as `href="#…"` anchors, and never strip their href afterwards to satisfy the validator: every `#…` href is checked as an in-page anchor with a required target.

## Build and verify

1. Reuse suitable components. Prefer writing HTML directly, with structured chart JSON and the bundled packer when needed. A long report may use one cohesive builder if direct writing is impractical; do not split data/chart/build logic across multiple new scripts by default. Planned section-sized edits are allowed. Avoid truncation-based recovery and uncontrolled fragments.
2. For complete standalone HTML documents, use the fixed checker: `node <skill>/scripts/validate.mjs <output.html>` (single-file by default). For an intended resource bundle or website, pass `--delivery bundle` or `--delivery web`; never switch modes merely to silence a missing-image error. Components, fragments and framework source use the owning project's relevant checks; do not add html/head/body/title wrappers or a new build pipeline merely to satisfy the standalone checker. The checker's dependencies (`marked`, `parse5`, and their transitive `entities`) are vendored in this skill's `node_modules/`, so the checker runs offline with no install step — do not run `npm install` per report; re-run `npm install --omit=dev` in the skill directory only to update the vendored versions. If `node_modules/` is unavailable (for example after a partial copy of the skill), inspect structure/anchors/resource references directly and disclose reduced coverage.
3. Ordinary report delivery stops after the fixed structural check and any concrete repair. Do not launch a browser, probe CDP ports, search for screenshot scripts, capture images, or create previews merely because browser tools exist. Browser checks apply when the user explicitly requests them, when debugging an observed rendering/interaction defect, or during development of reusable chart components. Report the actual scope: structural validation is not visual/interaction verification. App workflows can test the actual changed interactions when needed.
4. Batch concrete fixes into one repair pass and recheck the final version. Stop cosmetic iteration afterward. If a blocker remains, simplify the affected region and verify once. If still blocked, report the defect; never claim success or leave the final repair unverified.

Use [quality gates](references/quality-gates.md) as the only checklist. Do not invent diagnostic scripts per issue, run historical slop audits or assign subjective scores. Deliver the file/link, actual verification and material limitations. Measure time savings on representative runs before claiming them.
