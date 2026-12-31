CzzEdit v0.5.2-alpha · Windows x64 포터블 실행 안내
==================================================

1. 실행 방법
   - 이 ZIP 파일의 압축을 원하는 폴더에 모두 풉니다. (압축 파일 안에서 바로 실행하지 마세요.)
   - CzzEdit-Rust.cmd 를 더블클릭하면 로컬 서버가 시작되고
     Microsoft Edge 또는 Chrome 앱 창(없으면 기본 브라우저)이 자동으로 열립니다.

2. Windows SmartScreen 경고 안내
   - 이 알파 빌드는 코드 서명 인증서가 없는 실행 파일입니다.
   - "Windows의 PC 보호" 창이 표시되면 [추가 정보] → [실행]을 눌러 실행할 수 있습니다.
   - 다운로드 파일의 무결성은 함께 제공된 SHA256SUMS-windows.txt 로 확인할 수 있습니다.
     (PowerShell: Get-FileHash .\CzzEdit-0.5.2-alpha-windows-x64.zip -Algorithm SHA256)

3. 데이터 저장 위치
   - 수집한 채팅 DB와 내보낸 파일은 아래 폴더에 저장됩니다.
     %LOCALAPPDATA%\CzzEdit\workspace

4. 자주 쓰는 실행 옵션 (터미널/명령 프롬프트)
   - 메모리 절약 모드:  CzzEdit-Rust.cmd --mode low-memory
   - 다른 포트 사용:    CzzEdit-Rust.cmd --port 8766

5. 종료 방법
   - 실행된 검은 콘솔 창에서 Ctrl+C 를 누르거나 콘솔 창을 닫으면 서버가 종료됩니다.
   - 앱/브라우저 창만 닫으면 로컬 서버는 계속 실행됩니다.

6. 라이선스
   - CzzEdit 코드: MIT License (LICENSE)
   - hls.js: 별도 라이선스 (hls.LICENSE)
