[English](../../README.md) | [简体中文](README.zh-CN.md) | [日本語](README.ja.md) | **한국어** | [Español](README.es.md) | [Deutsch](README.de.md) | [Français](README.fr.md)

# whoosh!

> 크로스 플랫폼, 공식 중계 서버 없는 제로 릴레이 P2P 파일 전송 및 멀티 디바이스 협업 도구 (Protocol · Signaling · Web · Desktop).

`whoosh!`는 **설치 없는 웹 브라우저 QR 스캔 기반 네트워크 간 P2P 전송**과 **네이티브 데스크톱 클라이언트 기반 LAN 최고 속도 전송**을 하나로 연결하며, 데스크톱 다중 모니터 KVM 키보드/마우스 공유 및 USB/블루투스 오프라인 직접 연결까지 확장할 수 있는 플러거블 전송 코어를 제공합니다.

---

## 저장소 구조

이 오픈소스 저장소에는 핵심 프로토콜, 무상태 시그널링 서버, 무설치 웹 포털 및 크로스 플랫폼 데스크톱 클라이언트가 포함되어 있습니다:

```text
whoosh/
├── crates/
│   ├── whoosh-protocol/   # Wire 프로토콜, 128-bit Room ID, HKDF / ChaCha20-Poly1305 #key 영지식 키 파생
│   ├── whoosh-core/       # Ed25519 TOFU 신원/신뢰 관리, mDNS 검색, 256KB AEAD 청크 전송 및 이어받기
│   ├── whoosh-kvm/        # 크로스 플랫폼 저지연 데스크톱 KVM 및 화면 가장자리 드래그 릴레이
│   └── whoosh-hwlink/     # USB (ADB / usbmuxd) 및 오프라인 하드웨어 직결 탐색
├── apps/
│   ├── signaling/         # 자체 호스팅 가능한 무상태 WebSocket 영지식 시그널링 서버 (Axum + Docker)
│   ├── web/               # whoosh! Web: React + WebRTC + Service Worker QR 전송 포털
│   └── desktop/           # whoosh! Desktop: 크로스 플랫폼 데스크톱 앱 (macOS / Windows / Linux)
├── docs/                  # PRD, 기술 명세, 디자인 문서 및 다국어 README
└── scripts/               # 데스크톱 패키징 스크립트
```

---

## 공식 모바일 컴패니언 앱 (iOS & Android)

앱 마켓의 무단 복제·스킨 변경 앱을 방지하고 스토어 정책을 준수하기 위해 **공식 모바일 앱(`whoosh-mobile`)은 별도의 비공개 저장소에서 관리되며 App Store 및 Google Play를 통해 독점 배포됩니다**. 오픈소스 `whoosh-protocol`과 완벽하게 호환됩니다:

- **100% 오픈소스 웹 대체 경로**: 모바일 앱을 설치하지 않아도 휴대폰 브라우저로 QR 코드를 스캔해 오픈소스 `whoosh! Web`에서 종단간 암호화 P2P 전송을 바로 사용할 수 있습니다.
- **공식 모바일 앱 전용 경험**: iOS 공유 시트 원탭 전송, Live Activity(Dynamic Island) 실시간 진행률, Android 상단 플로팅 아일랜드 드래그 전송 및 LAN 최고 속도 P2P 전송을 제공합니다.

---

## 빠른 시작

### 1. Rust 워크스페이스 테스트 실행
```bash
cargo test --workspace
```

### 2. 영지식 시그널링 서버 실행
```bash
cargo run -p whoosh-signaling
```
또는 Docker로 배포:
```bash
docker compose up -d
```

### 3. 웹 포털 실행 (`apps/web`)
```bash
cd apps/web
npm install
npm run dev
```

### 4. 데스크톱 UI 빌드 (`apps/desktop`)
```bash
cd apps/desktop
npm install
npm run build
```

---

## 데스크톱 및 macOS 단축키

| 동작 | macOS | Windows / Linux |
| :--- | :--- | :--- |
| 앱 완전 종료 | `Cmd + Q` | `Alt + F4` |
| 창 닫기 (메뉴 막대/트레이로 숨기기, Dock 클릭 시 복원) | `Cmd + W` | — |
| 창 최소화 / 앱 숨기기 | `Cmd + M` / `Cmd + H` | — |
| 복사 / 붙여넣기 / 잘라내기 / 전체 선택 / 실행 취소 | `Cmd + C / V / X / A / Z` | `Ctrl + C / V / X / A / Z` |
| 파일 선택 후 전송 | `Cmd + O` | `Ctrl + O` |
| QR 페어링 및 WebRTC | `Cmd + K` | `Ctrl + K` |
| 기기 및 전송 기록 새로고침 | `Cmd + R` | `Ctrl + R` |
| 설정 열기 | `Cmd + ,` | `Ctrl + ,` |
| 탭 전환 (홈 / QR / KVM / 직결) | `Cmd + 1 / 2 / 3 / 4` | `Ctrl + 1 / 2 / 3 / 4` |
| 팝업 닫기 / 홈으로 이동 | `Esc` | `Esc` |

---

## 라이선스 및 브랜드/에셋 권리 유보

- **소스 코드**: 본 저장소의 모든 소스 코드는 **[Apache License 2.0](../../LICENSE)** 라이선스를 따릅니다(허용적 오픈소스 의존성 정책은 [`deny.toml`](../../deny.toml) 참조).
- **상표 및 시각 에셋**: `whoosh!` 브랜드 이름, 로고, 앱 아이콘 및 오리지널 3D/일러스트 에셋은 **[`LICENSE-ASSETS.md`](../../LICENSE-ASSETS.md)** 에 따라 **All Rights Reserved**로 보호됩니다. 포크 및 파생 프로젝트는 허용되나, 보호되는 상표와 시각 에셋을 반드시 자체 제작 에셋으로 교체해야 합니다.
