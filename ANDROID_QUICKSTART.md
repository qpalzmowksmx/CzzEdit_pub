# CzzEdit Mobile 0.1.0-alpha · Android에서 표시하고 PC로 옮기기

Android 7.0(API 24) 이상 **ARM64** 휴대폰용 릴리스 APK([releases/CzzEdit-Mobile-0.1.0-alpha-arm64.apk](releases/CzzEdit-Mobile-0.1.0-alpha-arm64.apk), `21.7 MB`, 무결성 체크섬: [releases/SHA256SUMS.txt](releases/SHA256SUMS.txt)) 안내입니다.

휴대폰에서는 영상의 재생 시각을 직접 입력해 표시와 태그를 오프라인으로 기록합니다. 영상 재생, 컷 길이 결정, 편집기용 내보내기는 PC에서 진행합니다.

> **알파 서명 안내:** 현재 APK는 테스트용 Android 디버그 키로 서명된 릴리스(AOT + stripped Rust) 빌드입니다. Android 기기 설치 시 출처 확인 안내가 표시될 수 있으며, Google Play 스토어 배포용 서명은 아닙니다.

## 검증 범위

- Rust 워크스페이스 단위·통합 테스트: **`6/6` 통과** (`czzedit-ffi` 1 · `czzedit-sync` 2 · `mobile` 3)
- Flutter 단위·위젯 테스트 (`markers_test.dart`): **`3/3` 통과**
- Android SDK 에뮬레이터 (`Medium_Phone_API_36.1`, `arm64-v8a`):
  - 온디바이스 FFI 통합 테스트 (`workspace_test.dart`): **`All tests passed!`** (SQLite v4 `no_backup` 저장, 회차 등록, `TIME_RANGE` 검증, 재실행 유지, 개인 메모 제외 JSONL 내보내기, 200건 페이지네이션·삭제)
  - 릴리스 APK 설치·콜드 실행: **`Status: ok`**, 크래시/FATAL/SIGSEGV/UnsatisfiedLinkError **0건**
- APK 내부 바이너리 점검: `libapp.so` / `libczzedit_ffi.so` 내 개인 경로 및 사용자 식별 문자열 **0건** (`RUSTFLAGS --remap-path-prefix` 적용)

## 설치 방법

1. [releases/CzzEdit-Mobile-0.1.0-alpha-arm64.apk](releases/CzzEdit-Mobile-0.1.0-alpha-arm64.apk)를 휴대폰 다운로드 폴더로 복사하거나 `adb`로 설치합니다.

   ```sh
   adb devices -l
   SERIAL="연결한 기기 ID"
   adb -s "${SERIAL:?}" install -r releases/CzzEdit-Mobile-0.1.0-alpha-arm64.apk
   ```

2. SHA256 무결성은 다음 명령으로 확인할 수 있습니다.

   ```sh
   shasum -a 256 -c releases/SHA256SUMS.txt
   ```

## 사용 흐름

1. **회차 가져오기:** PC에서 내보낸 회차 `.json` 파일을 앱의 **회차 가져오기**로 엽니다. (가져온 뒤에는 오프라인·비행기 모드에서도 동작합니다.)
2. **표시 기록:** **표시** 탭에서 숫자 키패드로 재생 시각을 입력합니다. 예: `1 → 2 → 3`은 `00:01:23`, **10초 빼기**를 누르면 `00:01:13`입니다. 태그를 최대 3개 선택하고 **표시 저장**을 누릅니다. 개인 메모는 저장 전에 **개인 메모 → 적용**을 누릅니다.
3. **검토:** **검토** 탭에서 기록한 시각과 태그를 시간순으로 확인합니다.
4. **PC 전달:** **PC 전달 → 표시 파일 저장**에서 `.jsonl` 파일을 저장해 PC로 옮깁니다. **개인 메모는 기기에만 남고 반환 파일에는 포함되지 않습니다.**

## 참고 및 주의 사항

- 실제 회차를 PC와 주고받으려면 데스크톱 **CzzEdit (`v0.5.2-alpha`, `CzzEdit-0.5.2-alpha-arm64.dmg`)** 및 v4 작업 폴더와 `czzedit-sync` 도구가 필요합니다.
- **앱을 삭제하거나 앱 데이터를 지우면 개인 메모와 기기 내 표시가 사라집니다.** 이 알파 버전은 자동 클라우드 백업이나 Drive 동기화를 제공하지 않습니다.
- 실기기(Android 7.0~16) 장시간 사용 및 다양한 제조사 파일 앱 권한 동작은 추가 검증이 필요합니다.
