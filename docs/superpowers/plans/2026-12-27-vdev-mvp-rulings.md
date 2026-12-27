# 구현 중 내린 결정

계획과 다르게 하거나 계획에 없던 것을 정한 기록이다. 형식: 결정 — 이유 — 틀렸을 때의 비용.

- Pre-flight T8: Ruling: `pub type Copy` renamed `CopyFn` — it would shadow the std Copy trait — cost if wrong: none, name only.
- Pre-flight T7→T10: Ruling: App also exposes `pub fn attach(&mut self, Target) -> Vec<Effect>` — T10 attaches directly when there is a single tab, and update() has no message for that — cost if wrong: one extra public method.
- Task 2: Ruling: PowerShell commands run as `& ([scriptblock]::Create('...'))` instead of a bare -Command string — probing showed pwsh exits 1 with NO output on a syntax error and 5.1 prints it in CP949 — cost if wrong: error positions in messages refer to the block.
- Task 2: Ruling: $input is fed from an explicit UTF-8 read, so the README limitation in Task 10 about $input no longer applies — cost if wrong: $input is materialised instead of streamed.
- Task 2: Ruling: added ShellKind::quote (used here and by Task 5 to_curl) — one quoting rule instead of two — cost if wrong: none.
- Task 2: Ruling: verification runs through check.sh (same tests, clippy, fmt, in parallel) — asked to keep slow commands short — cost if wrong: none, same coverage.
- Task 2: Ruling: process trees are killed in-process, parent first, instead of taskkill /T — taskkill kills leaves first (the shell can go on to its next command) and Job Objects miss children of the Store pwsh (both observed) — cost if wrong: ~60 lines of Win32 code to maintain.
- Task 3: Ruling: launch returns Option<Target> and opens the URL as a new tab when a browser already answers; new_tab is public — otherwise --launch URL would silently ignore the URL — cost if wrong: one extra tab.
- Task 3: Ruling: URLs without a scheme get http:// — localhost:3000 is the common case — cost if wrong: https-only hosts rely on redirect.
- Task 4: Ruling: an element whose only child is text is one row (<h1>제목</h1>) and DomTree owns `selected` plus row_of/set_attributes — every heading would otherwise need expanding, and selecting by node keeps the cursor stable while the page mutates — cost if wrong: Elements layout differs slightly from the spec sketch.
- Task 4: Ruling: DomChange::StaleAttributes added for DOM.inlineStyleInvalidated — element.style changes are only reported that way, labels would go stale — cost if wrong: one extra effect in Tasks 7 and 8.
- Task 5: Ruling: request methods are quoted unless alphanumeric — HTTP tokens allow backticks and |, so a page could smuggle a command into a pasted curl line — cost if wrong: none.
- Task 6: Ruling: a paste is a run of 3+ keys within 10ms (or more input pending), not 2 — a Korean IME delivers the composed syllable and Enter together, so /검색어<Enter> would not submit — cost if wrong: pasting one character plus newline submits.
- Task 7: Ruling: text helpers live in src/text.rs (not ui/text.rs) — the pager in app/ needs clean and wrap, and app must not depend on ui — cost if wrong: none.
- Task 7: Ruling: requests carry a vdev serial; popups and bodies are keyed by it — redirects reuse the CDP id — cost if wrong: none.
- Task 7: Ruling: Enter opens a console entry in a pager (full JSON for objects), via Destination::Popup — stack traces are unreadable on one row — cost if wrong: one extra key meaning.
- Task 7: Ruling: logs stop following the tail while y, :, / or a popup is pending — otherwise yy could copy a line that arrived after the user looked — cost if wrong: tail pauses briefly.
- Task 7: Ruling: only one evaluation at a time, and no evaluation without a tab — the shell part must not run when the JS cannot — cost if wrong: long awaits need Ctrl-c first.
- Task 8: Ruling: Client::call delivers replies in event order; getDocument and getAttributes use it — through a spawned task a mutation right after getDocument could be applied before the document and lost — cost if wrong: none.
- Task 8: Ruling: `:!` output is its own Outcome::Piped and shares `running` with JS (Effect::Cancel, was CancelEval) — a hanging :! must be cancellable with Ctrl-c too — cost if wrong: :! and JS cannot overlap.
- Task 8: Ruling: cancel sends Runtime.terminateExecution only when the page does not answer within 300ms — otherwise it kills the page's next script — cost if wrong: a busy loop runs 300ms longer.
- Task 8: Ruling: on Windows, Korean request bodies in curl are \u-escaped (JSON) or piped (other) — curl.exe reads arguments in CP949 — cost if wrong: the piped form ends with an extra newline.
- Task 8: Ruling: {a: 1} is evaluated as an object, like DevTools — cost if wrong: one extra compile call for input wrapped in braces.
- Task 9: Ruling: popups fill the body instead of floating, and empty views explain the next step — more text fits and no border math — cost if wrong: none.
- Task 10: Ruling: pastes are detected by how many keys arrive in one read (3+), then Enter is distrusted for 500ms — tracing showed drawing delays reads by up to 480ms, so gaps between keys prove nothing — cost if wrong: Enter within 0.5s of a paste needs a second press.
- Task 10: Ruling: bracketed paste is enabled on Unix only — crossterm cannot parse it on Windows — cost if wrong: none on Windows.
- Task 10: Ruling: a DOM search is repeated if the document was replaced meanwhile — Chrome drops results on reload — cost if wrong: none.
- Task 10: Ruling: VDEV_PROFILE overrides the browser profile path — needed to test --launch without touching the user's profile — cost if wrong: one environment variable.
- Task 10: Ruling: Step 4 (manual check) is mostly automated: tests/tui.rs drives the real binary through ConPTY; highlight checked by screenshot; --launch and clipboard by --ignored tests — cost if wrong: Windows Terminal itself was not driven.
- Final: Ruling: unknown shells (nu, tcsh, cmd) are refused — their quoting rules are unknown, so copied commands could be misread — cost if wrong: those users need --shell.
- Final: minor (deferred): on Windows a grandchild started with cmd /c start /b survives a timeout.
- Final: minor (deferred): a regex directly after ')' is read as division by the sh parser.
