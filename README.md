# 타이포 블루

**타이포 블루**는 한국어 사용자를 위한 블로그 플랫폼입니다. 블로그는
ActivityPub으로 연합되어 Mastodon, Misskey 등 연합우주에서 팔로우할 수 있고,
이메일 구독자에게 새 글을 보낼 수 있습니다.

## 기술 스택

- **Rust**, [axum](https://github.com/tokio-rs/axum) 웹 서버
- **[minijinja](https://github.com/mitsuhiko/minijinja)** 템플릿 (`templates/`)
- **PostgreSQL**, [sqlx](https://github.com/launchbadge/sqlx)
- **[ojak](https://github.com/eunha-space/ojak)**: ActivityPub 연합
  (WebFinger, NodeInfo, 서명된 수신함과 발신 큐)
- **TipTap** 글 편집기 (`editor/`, TypeScript, esbuild로 번들)
- **Argon2** 비밀번호 해싱, **Cloudflare Email Service** 이메일, **Cloudflare R2** 이미지

템플릿, 정적 파일, 마이그레이션은 모두 바이너리에 들어 있어, 서버는 실행
파일 하나입니다.

## 시작하기

필요한 것: Rust, PostgreSQL. 편집기를 고칠 때만 Node와 pnpm
(`mise install`로 모두 설치할 수 있습니다).

```bash
cp .env.sample .env   # DATABASE_URL과 SITE_URL을 채웁니다
set -a; . ./.env; set +a
cargo run -- migrate  # 마이그레이션 적용
cargo run             # http://localhost:3000
```

이메일 발송(`CLOUDFLARE_*`)을 설정하지 않으면 이메일은 보내지 않고 로그에 남습니다. 로그인
코드도 로그에서 확인할 수 있습니다.

### 명령

| 명령 | 하는 일 |
| --- | --- |
| `typo-blue serve` | 사이트를 서비스하고 이메일·연합 큐를 처리합니다 (기본값) |
| `typo-blue migrate` | 데이터베이스 마이그레이션을 적용합니다 |

### 환경 변수

`.env.sample`에 모두 설명되어 있습니다. Next.js 시절의 `NEXT_PUBLIC_URL`,
`NEXT_PUBLIC_DOMAIN`, `NEXT_PUBLIC_R2_PUBLIC_URL`은 각각 `SITE_URL`,
`SITE_DOMAIN`, `R2_PUBLIC_URL`이 되었습니다.

## 프로젝트 구조

```
src/
  main.rs          serve, migrate 명령
  config.rs        환경 변수
  auth.rs          세션, 비밀번호, 로그인 코드
  migrate.rs       sqlx 마이그레이터, drizzle로 마이그레이션한 DB 이어받기
  email.rs         이메일 큐와 Cloudflare Email Service
  federation/      ojak 설정: 액터, 수신함, 발신
  web/             페이지와 API
    site.rs        홈, 소개, 블로그 만들기
    account.rs     로그인, 계정
    blog.rs        블로그, 글, 피드, 구독
    owner.rs       글쓰기, 설정, 구독자, 연합우주, 알림, 달력, 통계
    api.rs         이미지, 이메일 추적, 페이지 조회
    admin.rs       관리자
templates/         minijinja 템플릿
static/            style.css, app.js, editor.js(빌드 결과), favicon
editor/            TipTap 편집기 소스
migrations/        SQL 마이그레이션 (sqlx)
scripts/           릴리스 빌드와 스모크 테스트
```

## 개발

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

편집기를 고쳤다면 `editor/`에서 다시 빌드하고 `static/editor.js`를 함께
커밋합니다. CI는 번들이 소스와 같은지 확인합니다.

```bash
cd editor && pnpm install && pnpm run check && pnpm run build
```

### 마이그레이션

sqlx 마이그레이터를 씁니다. `migrations/0031_이름.sql`처럼 다음 번호로 파일을
추가하면 (`sqlx migrate add 이름`도 됩니다) 바이너리에 들어가고
`typo-blue migrate`가 적용합니다. 이미 적용된 파일은 고치지 않습니다.
`_sqlx_migrations`가 파일의 체크섬을 기록합니다.

Next.js 앱이 drizzle로 마이그레이션한 데이터베이스는 처음 실행할 때 drizzle이
적용한 마이그레이션을 `_sqlx_migrations`에 적용된 것으로 기록하고 이어서
진행합니다.

### ActivityPub 액터 ID

새 블로그의 액터는 `/ap/actors/{UUID}`입니다. 블로그 주소(슬러그)를 바꿔도
액터 ID는 그대로이고, 연합을 껐다 켜면 새 UUID를 받아 이전 ID를 다시 쓰지
않습니다. Fedify 시절에 만든 액터는 `/ap/users/{슬러그}`를 유지합니다.
액터는 `actor.iri`에 저장된 주소에서만 서비스됩니다.

## 배포

`main`의 커밋마다 CI의 `native` 작업이 macOS(Apple Silicon)에서
`scripts/build-native.sh`로 릴리스 tarball을 만들고
`scripts/smoke-test-native.sh`로 새 PostgreSQL에 대해 확인합니다. 배포는 별도
인프라 저장소에서 합니다.

## 라이선스

[LICENSE](LICENSE)를 보세요.
