# vdev

터미널에서 Vim 키로 쓰는 Chromium DevTools입니다. 페이지의 DOM과 스타일, 콘솔, 네트워크, 소스, 저장소, 성능을 마우스 없이 다루고, 로컬 셸의 출력을 페이지의 JS에 바로 넣을 수 있습니다.

```
 1 Elements  2 Con  3 Net  4 Sou  5 App  6 Per            http://localhost:3000/
  ▾ <body>                                   │ 240 × 48
    ▾ <main id="app">                        │   padding: 8 16 8 16
>       <button class="buy">사기</button>    │ .buy {                 app.css:12
      ▸ <footer>                             │   color: white;
 NORMAL                                                               /buy  2/5
```

## 설치와 실행

```powershell
cargo install --path .
vdev                   # 열려 있는 탭 중에서 고르기
vdev localhost:3000    # 새 탭으로 열기. vdev 3000도 같음
```

평소 쓰는 Chrome에 그대로 연결합니다. Chrome 144 이상이 필요하고, 처음 한 번은 원격 디버깅을 켜야 합니다.

1. Chrome 주소창에 `chrome://inspect/#remote-debugging`을 입력합니다.
2. "Allow remote debugging for this browser instance"를 켭니다.

그다음부터는 vdev를 실행할 때마다 Chrome이 연결을 허용할지 묻습니다. 허용을 누르면 연결됩니다.

평소 쓰는 Chrome과 분리하려면 `--isolated`를 쓰세요. 전용 프로필(`~/.vdev/chrome-profile`)로 Chrome을 띄우고 허용을 묻지 않습니다. 로그인은 이 프로필에서 따로 해야 하고, 한 번 하면 유지됩니다. 위치를 바꾸려면 환경 변수 `VDEV_PROFILE`에 경로를 지정하세요.

| 옵션 | 설명 |
|---|---|
| `--isolated` | 전용 프로필을 쓰는 브라우저에 연결. 없으면 띄움 |
| `--port N` | `--remote-debugging-port=N`으로 직접 띄운 브라우저에 연결. 9222번은 지정하지 않아도 먼저 찾음 |
| `--shell NAME` | 로컬 명령에 쓸 셸. 기본값은 Windows에서 `pwsh`(없으면 `powershell`), Unix에서 `$SHELL`. `bash`, `zsh`, `fish`, `pwsh`, `powershell`을 지원하고 `cmd`는 지원하지 않음 |

> 평소 쓰는 Chrome에 연결한 동안 vdev는 메일이나 은행처럼 로그인된 탭도 모두 다룰 수 있습니다. 직접 실행한 vdev가 아닌데 허용을 묻는다면 거절하세요. `--isolated`나 `--port`로 쓰는 브라우저는 허용을 묻지 않으므로, 이 PC의 다른 프로그램도 조종할 수 있습니다. 그 브라우저에는 개발에 필요한 계정만 로그인하세요.

## 키

| 어디서나 | |
|---|---|
| `1` ~ `6`, `Tab` `Shift-Tab` | 탭 전환 |
| `j` `k`, `gg` `G`, `Ctrl-d` `Ctrl-u` | 이동 |
| `/`, `n` `N` | 검색. Elements에서는 텍스트, CSS 선택자, XPath를 모두 받고, 상세 화면 안에서도 동작 |
| `yy` | 복사 (HTML, 로그나 객체의 JSON, 응답 본문) |
| `Enter` | 펼치기, 로그 전체 보기, 요청 상세 |
| `r`, `R` | 새로고침, 캐시 없이 새로고침 |
| `Esc`, `q` | 닫기. 목록에서 `q`를 두 번 누르면 종료 |
| `?` | 도움말 |

| 뷰별 | |
|---|---|
| Elements | `h` `l` 접기와 펼치기, `v` 잘린 줄까지 HTML 전체 보기, `e` HTML 고치기, `dd` 요소 지우기, `u` `Ctrl-r` 되돌리기와 다시 하기, `s` 스타일 고치기, `ys` CSS 선택자 복사, `J` `K` Styles 패널 스크롤 |
| 스타일 (`s`) | `Enter` 선언(비우면 지움)이나 선택자 고치기, `a` 선언 추가, `o` 새 규칙 추가, `Space` 켜고 끄기, `dd` 지우기, `Ctrl-a` `Ctrl-x` 숫자 올리기와 내리기, `v` 전체 보기, `u` `Ctrl-r` 되돌리기와 다시 하기 |
| Console | `i` JS 입력(어느 탭에서나), `f` `F` 수준 필터, 입력 중 `↑` `↓` 이전 입력, `Ctrl-c` 실행 취소 |
| Network | `f` `F` 종류 필터, `yc` curl 명령으로 복사. 지금 쓰는 셸의 따옴표 규칙을 따르므로 다른 셸(특히 `cmd`)에는 붙여넣지 마세요 |
| Sources | `Enter` 파일 내용 보기 |
| Application | 로컬·세션 스토리지와 쿠키. `Enter` 값 보기, `e` 고치기, `a` 추가, `dd` 지우기 |
| Performance | Core Web Vitals, CPU, JS 힙. 1초마다 갱신 |

| 명령 | |
|---|---|
| `:w 파일`, `:w! 파일` | 선택한 항목을 저장. `!`를 붙이면 덮어씀 |
| `:!명령` | 선택한 항목을 로컬 명령의 표준 입력으로 넘김. 예: `:!jq .items` |
| `:goto 주소` | 페이지 이동 |
| `:tabs` | 다른 브라우저 탭에 연결. 목록에서 `/`로 검색 |
| `:clear` | 현재 로그 지우기 |
| `:q` | 종료 |

HTML, 스토리지 값, 쿠키는 여러 줄 편집기에서 고칩니다. `Ctrl-s`로 적용하고 `Esc`로 취소합니다. 쿠키는 `Set-Cookie`처럼 첫 줄에 `이름=값`, 그 아래에 `Domain`, `Path`, `Max-Age`(초), `HttpOnly`, `Secure`, `SameSite`를 한 줄에 하나씩 적습니다.

열어 둔 화면은 페이지를 따라 바뀝니다. 탭 목록, 요소와 스타일, 파일 목록과 내용, 스토리지 값이 늦어도 1초 안에 갱신되고, 새로고침해도 선택한 요소를 다시 찾아갑니다.

한글 입력 상태에서도 Normal 모드의 키가 동작합니다(`ㅓ` = `j`).

## 셸 브릿지

콘솔 입력에 `` sh`...` ``를 쓰면 로컬 셸에서 먼저 실행하고, 그 출력을 JS 문자열로 바꿔 넣습니다.

```js
JSON.parse(sh`cat fixtures/user.json`).name
localStorage.setItem('token', sh`gh auth token`)
document.title = sh`git branch --show-current`
```

- 프롬프트에서 직접 Enter를 눌렀을 때만 실행합니다. 페이지가 보낸 텍스트나 셸 출력에 들어 있는 `` sh`...` ``는 실행하지 않고, 붙여넣은 줄바꿈도 실행으로 치지 않습니다.
- 명령이 실패하거나 30초를 넘기면 오류를 보여 주고 JS는 실행하지 않습니다.
- `${...}`는 JS 보간이 아니라 셸 변수로 넘어갑니다. 백틱은 `` \` ``로 씁니다.
- 명령이 백슬래시로 끝나면 닫는 백틱과 붙지 않게 공백을 하나 두세요. 예: `` sh`dir C:\ ` ``
- 조건문 안에 있어도 항상 실행됩니다. JS보다 먼저 치환하기 때문입니다.

셸 출력은 페이지의 JS가 읽을 수 있습니다. 믿을 수 없는 페이지에서 비밀 값을 넣지 마세요.

## 알아 둘 점

- 고친 HTML과 스타일은 DevTools처럼 열려 있는 페이지에만 적용됩니다. 새로고침하면 사라지고 원본 파일은 바뀌지 않습니다. 스토리지 값과 쿠키는 브라우저에 저장됩니다.
- Styles 패널은 터미널 폭이 100칸 이상일 때, Network 워터폴은 110칸 이상일 때 나옵니다.
- `:w`는 이미지 같은 바이너리 본문을 원본 그대로 저장합니다. EUC-KR처럼 UTF-8이 아닌 텍스트는 Chrome이 디코딩해서 넘기므로 UTF-8로 저장됩니다.
- 로그와 요청은 각각 최근 5,000개만 보관합니다.
- 붙여넣은 직후 0.5초 안에 누른 Enter는 실행으로 치지 않습니다. 한 번 더 누르면 됩니다.

## 아직 없는 것

JS 파일 편집, JS 중단점, 요청 가로채기, iframe 내부 탐색, WebSocket 메시지, 설정 파일.

## 개발

```powershell
cargo test
```

통합 테스트는 설치된 Chrome을 headless로 띄웁니다. 창이 뜨는 `--isolated` 테스트는 `cargo test -- --ignored`로 따로 돌립니다. 구조는 단순합니다. `app`은 I/O가 없는 상태 머신이라 `Msg`를 받아 `Effect`를 돌려주고, `effects`가 그것을 브라우저와 셸에서 실행합니다. `ui`는 상태를 그리기만 합니다.
