# 에이전트 지침

- `crates/nullime-engine`이나 `platform/windows-engine`을 바꿨으면, 결과를 보고하기 전에 `scripts/build-macos.sh --engine`으로 macOS 엔진을 다시 빌드해 교체한다. 사용자가 묻지 않아도 한다. 실행 중인 NullIME는 조합 중이 아닐 때 다음 키 직전에 새 엔진을 읽으므로 앱을 다시 켤 필요는 없다.
