# 에이전트 지침

- `crates/nullime-engine`이나 `platform/windows-engine`을 바꿨으면, 결과를 보고하기 전에 `scripts/build-macos.sh --engine`으로 macOS 엔진을 다시 빌드해 교체한다. 사용자가 묻지 않아도 한다. 실행 중인 NullIME는 조합 중이 아닐 때 다음 키 직전에 새 엔진을 읽으므로 앱을 다시 켤 필요는 없다.
- 수정을 하나 끝낼 때마다 묻지 않고 `main`에 커밋한다. 안전하면 바로 푸시까지 한다. 안전하다는 것은 `origin/main` 위로 rebase가 충돌 없이 끝났고, 그 뒤 엔진 테스트(`cargo test -p nullime-engine`)와 `mixed.tsv` 평가가 고치기 전보다 나빠지지 않았다는 뜻이다.
