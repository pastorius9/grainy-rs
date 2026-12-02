//! The app's own strings: texts the oracle does not have (render times, export progress…). Korean is the source
//! language, as in the oracle; English comes from [`ENGLISH`]. Oracle strings go through `grainy_i18n::tr` as
//! they are; [`tr`] falls back to it, so it can be used for both.

use grainy_i18n::Language;

/// Korean source → English, for the strings this crate adds.
pub const ENGLISH: &[(&str, &str)] = &[
    ("실행 취소는 열린 사진에만 적용됩니다.", "Undo affects only the open photo."),
    ("다른 사진은 각 사진의 보정 기록에서 복원하세요.", "Restore other photos individually from their edit history."),
    ("다른 사진은 한 장씩 열어 실행 취소하세요.", "Open each other photo and use Undo."),
    ("열린 사진에서 실행 취소", "Undo on the open photo"),
    ("열린 사진에서 다시 실행", "Redo on the open photo"),
    ("{0} · 1장 변경", "{0} · 1 photo changed"),
    ("마스크 포함", "Include masks"),
    ("복구 포함", "Include healing"),
    ("포함할 마스크가 없습니다.", "No masks to include."),
    ("포함할 복구 작업이 없습니다.", "No healing edits to include."),
    ("‘{0}’ 프리셋을 교체할까요? 선택하지 않은 항목은 기존 프리셋에서도 빠집니다.", "Replace ‘{0}’? Unchecked items will be removed from the saved preset."),
    ("교체", "Replace"),
    ("먼지 일괄 제거 창에서 ‘다시 적용’을 누르면 이번 취소를 되돌립니다.", "Choose ‘Apply again’ in the batch dust removal window to restore these edits."),
    ("이 보정을 다시 적용하려면 AI에게 최근 일괄 작업을 다시 실행해 달라고 하세요.", "Ask AI to redo the last batch to restore these edits."),
    ("교체할 프리셋이 삭제되었습니다.", "The preset to replace was deleted."),
    ("패널 꺼짐", "Panel off"),
    ("패널 켜짐", "Panel on"),
    (
        "원본 파일이 없어 RAW 기본 보정으로 초기화할 수 없습니다.",
        "Cannot reset to RAW defaults because the original file is missing.",
    ),
    (
        "원본 파일을 읽을 수 없어 RAW 기본 보정으로 초기화할 수 없습니다.",
        "Cannot reset to RAW defaults because the original file cannot be read.",
    ),
    (
        "원본 파일을 확인한 뒤 초기화합니다.",
        "This photo will be reset after its original file is checked.",
    ),
    (
        "{0}장의 원본 파일을 확인한 뒤 초기화합니다.",
        "Checking original files before resetting {0} photos.",
    ),
    (
        "{0} · 1장 변경 · 1장 원본 확인 대기 중",
        "{0} · 1 photo changed · waiting for 1 original file",
    ),
    (
        "{0} · 1장 변경 · {1}장 원본 확인 대기 중",
        "{0} · 1 photo changed · waiting for {1} original files",
    ),
    (
        "{0} · {1}장 변경 · 1장 원본 확인 대기 중",
        "{0} · {1} photos changed · waiting for 1 original file",
    ),
    (
        "{0} · {1}장 변경 · {2}장 원본 확인 대기 중",
        "{0} · {1} photos changed · waiting for {2} original files",
    ),
    (
        "원본 파일이 응답하지 않아 초기화하지 못했습니다.",
        "Could not reset because the original file did not respond.",
    ),
    (
        "{0}장의 원본 파일이 응답하지 않아 초기화하지 못했습니다.",
        "Could not reset {0} photos because their original files did not respond.",
    ),
    (
        "다른 원본 파일이 응답하지 않아 초기화하지 못했습니다.",
        "Could not reset because other original files did not respond.",
    ),
    (
        "다른 원본 파일이 응답하지 않아 {0}장을 초기화하지 못했습니다.",
        "Could not reset {0} photos because other original files did not respond.",
    ),
    ("응답 없음 {0}장", "{0} timed out"),
    ("확인하지 못함 {0}장", "{0} not checked"),
    ("원본 없음 {0}장", "{0} missing"),
    ("읽기 실패 {0}장", "{0} unreadable"),
    ("오류 {0}장 ({1})", "{0} failed ({1})"),
    ("{0} 켜짐", "{0} on"),
    ("{0} 꺼짐", "{0} off"),
    ("+{0}", "+{0}"),
    ("흑백 혼합", "B&W mix"),
    ("채널 곡선", "Channel curves"),
    ("파라메트릭 곡선", "Parametric curve"),
    ("화면 글꼴 Archivo · Noto Sans KR (SIL OFL 1.1).", "Interface fonts: Archivo · Noto Sans KR (SIL OFL 1.1)."),
    ("THIRD_PARTY_LICENSES 폴더", "THIRD_PARTY_LICENSES folder"),
    ("THIRD_PARTY_NOTICES.txt 파일", "THIRD_PARTY_NOTICES.txt file"),
    ("커브 점의 수가 올바르지 않습니다.", "Invalid number of curve points."),
    ("XMP 문서의 중첩이 지원 범위를 넘었습니다.", "The XMP document is nested too deeply."),
    ("XMP 파일이 지원 크기를 넘었습니다.", "The XMP file exceeds the size limit."),
    ("검색 조건의 중첩이 지원 범위를 넘었습니다.", "The search rules are nested too deeply."),
    ("모델 이름 또는 세션 ID가 올바르지 않습니다.", "Invalid model name or session ID."),
    ("렌즈 프로파일 파일이 지원 크기(16MB)를 넘었습니다.", "The lens profile exceeds the 16 MB limit."),
    ("Lightroom 카탈로그 셀 크기가 지원 한도를 넘었습니다.", "A Lightroom catalog cell exceeds the size limit."),
    ("Lightroom 카탈로그 바이너리 크기가 지원 한도를 넘었습니다.", "A binary value in the Lightroom catalog exceeds the size limit."),
    ("카탈로그가 사용 중이어서 안전 백업을 만들 수 없습니다.", "The catalog is busy. A safety backup could not be created."),
    ("프리셋 파일이 지원 크기(16MB)를 넘었습니다.", "The preset file exceeds the 16 MB limit."),
    ("프로파일 파일이 지원 크기(16MB)를 넘었습니다.", "The profile file exceeds the 16 MB limit."),
    ("사진 경로가 비어 있습니다.", "The photo path is empty."),
    ("현재 열려 있는 라이브러리와 같은 폴더입니다.", "This is the folder of the open library."),
    ("파이썬 Grainy 미리보기 폴더를 읽지 못했습니다.", "Could not read the Python Grainy preview folder."),
    ("소스 폴더가 심볼릭 링크입니다.", "The source folder is a symbolic link."),
    ("소스 폴더가 디렉터리가 아닙니다.", "The source path is not a directory."),
    ("가져올 파일 수가 지원 한도를 넘었습니다.", "The import exceeds the file count limit."),
    ("카메라 프로파일 JSON 중첩이 너무 깊습니다.", "The camera profile JSON is nested too deeply."),
    ("렌즈 보정 XML 중첩 한도를 초과했습니다.", "The lens correction XML is nested too deeply."),
    ("렌즈 데이터베이스 XML 파일이 지원 크기를 넘었습니다.", "The lens database XML exceeds the size limit."),
    ("렌즈 데이터베이스 XML이 UTF-8이 아닙니다.", "The lens database XML is not UTF-8."),
    ("안전 백업 파일 이름을 만들 수 없습니다.", "Could not create a filename for the safety backup."),
    ("원본과 같은 위치로 내보낼 수 없습니다.", "Export to a different location from the original."),
    ("XMP 문서 구문을 읽지 못했습니다.", "Could not parse the XMP document."),
    ("{0} (복구 실패: {1})", "{0} (recovery failed: {1})"),
    ("{0} (원래 폴더 복구 실패: {1})", "{0} (could not restore the original folder: {1})"),
    ("크리에이티브 프로파일 파일은 16 MiB 이하여야 합니다.", "Creative profile exceeds 16 MiB"),
    ("테이블 데이터가 잘렸습니다.", "Truncated table"),
    ("지원하지 않는 룩 테이블 버전입니다.", "Unsupported look table version"),
    ("룩 테이블의 크기가 올바르지 않습니다.", "Invalid look table dimensions"),
    ("지원하지 않는 RGB 원색입니다.", "Unsupported RGB primaries"),
    ("지원하지 않는 RGB 전달 함수입니다.", "Unsupported RGB transfer function"),
    ("지원하지 않는 RGB 테이블 버전입니다.", "Unsupported RGB table version"),
    ("RGB 테이블의 크기가 올바르지 않습니다.", "Invalid RGB table dimensions"),
    ("지원하지 않는 RGB 색역 매핑입니다.", "Unsupported RGB gamut mapping"),
    ("큐브의 값이 올바르지 않습니다.", "Invalid cube value"),
    ("큐브의 행이 올바르지 않습니다.", "Invalid cube row"),
    ("큐브의 크기는 2~128이어야 합니다.", "Cube size must be 2–128"),
    ("큐브의 크기가 올바르지 않습니다.", "Invalid cube size"),
    ("큐브에 알 수 없는 지시문이나 값이 있습니다.", "Unexpected cube directive or sample"),
    ("큐브가 불완전하거나 입력 범위가 올바르지 않습니다.", "Incomplete cube or invalid input domain"),
    ("내장된 크리에이티브 룩이나 RGB 테이블이 없습니다.", "No embedded creative look or RGB table"),
    ("RGB 테이블의 강도가 올바르지 않습니다.", "Invalid RGB table amount"),
    ("룩 테이블의 해시가 올바르지 않습니다.", "Invalid LookTable digest"),
    ("RGB 테이블의 해시가 올바르지 않습니다.", "Invalid RGBTable digest"),
    ("프로파일 테이블이 너무 큽니다.", "Big table is too large"),
    ("프로파일 테이블 인코딩이 올바르지 않습니다.", "Invalid big table encoding"),
    ("프로파일 테이블 값이 허용 범위를 넘었습니다.", "Big table overflow"),
    ("프로파일 테이블이 잘렸습니다.", "Truncated big table"),
    ("프로파일 테이블의 길이가 누락되었습니다.", "Missing big table length"),
    ("압축을 푼 프로파일 테이블이 허용 크기를 넘었습니다.", "Big table expands beyond limit"),
    ("프로파일 테이블 크기가 일치하지 않습니다.", "Big table size mismatch"),
    ("DNG 내장 게인 맵", "Embedded DNG gain map"),
    ("크리에이티브 프로파일", "Creative profiles"),
    ("프로파일 추가…", "Add profile…"),
    ("그림자 색조", "Shadows Tint"),
    ("프리셋 강도", "Preset amount"),
    ("프로파일 강도", "Profile amount"),
    ("입력", "Input"),
    ("출력", "Output"),
    ("이 단계에서 스냅샷 만들기", "Create snapshot from this step"),
    ("보정 기록 지우기", "Clear history"),
    ("Grainy RS {0}의 달라진 점", "What's new in Grainy RS {0}"),
    ("Grainy RS가 {0} 버전으로 업데이트되었습니다.", "Grainy RS has been updated to version {0}."),
    ("AI에게 시키기 (로그인·모델 선택)…", "Ask AI (Sign In · Model)…"),
    ("프로그램 기본 모델", "Program default"),
    ("직접 입력", "Custom"),
    ("Claude Sonnet (권장)", "Claude Sonnet (Recommended)"),
    ("Claude Opus (최고 품질)", "Claude Opus (Highest quality)"),
    ("Claude Haiku (빠름)", "Claude Haiku (Fast)"),
    ("GPT-5.4 (권장)", "GPT-5.4 (Recommended)"),
    ("GPT-5.4 Mini (빠름)", "GPT-5.4 Mini (Fast)"),
    ("o3 (추론)", "o3 (Reasoning)"),
    ("Gemini 2.5 Pro (권장)", "Gemini 2.5 Pro (Recommended)"),
    ("Gemini 2.5 Flash (빠름)", "Gemini 2.5 Flash (Fast)"),
    (
        "자동 색 세기 슬라이더로 적용 정도(0–100%)를 실시간으로 조절할 수 있습니다.",
        "Adjust the Auto Color strength (0–100%) live after applying.",
    ),
    ("AI 노이즈 제거", "AI Denoise"),
    ("GPU 협업 패치 AI 디노이즈 · 로컬 오프라인 처리", "GPU Collaborative Patch AI Denoise · Local Offline"),
    ("소프트 프루핑", "Soft Proofing"),
    ("소프트 프루핑 끄기", "Off"),
    ("색역 경고 표시", "Show Gamut Warning"),
    ("블랙 포인트 보정 (BPC)", "Black Point Compensation (BPC)"),
    ("소프트 프루핑 · {0}", "Soft Proof · {0}"),
    ("소프트 프루핑 · {0} (색역 경고)", "Soft Proof · {0} (Gamut Warning)"),
    ("그림자", "Shadows"),
    ("중간톤", "Midtones"),
    (
        "숫자를 입력하거나 ↑/↓(Shift: 10배) 키로 미세 조정한 뒤 Enter 또는 다른 곳을 클릭해 적용합니다.",
        "Type a number or press Up/Down (Shift: 10×) to fine-adjust, then press Enter or click away to apply.",
    ),
    ("16비트 무손실", "16-bit lossless"),
    ("품질", "Quality"),
    ("HDR 모니터 창 열기", "Open HDR monitor window"),
    ("HDR 모니터 창 닫기", "Close HDR monitor window"),
    ("HDR 모니터 · +{0} EV", "HDR monitor · +{0} EV"),
    ("Windows에서 HDR을 켜고 HDR 모니터의 밝기 정보를 확인해 주세요.", "Enable HDR in Windows and check the HDR monitor's reported luminance."),
    ("macOS 디스플레이 설정에서 HDR(EDR) 지원 모니터를 확인해 주세요.", "Enable HDR/EDR on an HDR-capable display in macOS Display settings."),
    ("HDR 미리보기를 열 수 없습니다 ({0}).", "The HDR preview could not be displayed ({0})."),
    ("Adobe 처리 버전 {0} → Grainy 현상 · {1}장", "Adobe process version {0} → Grainy rendering · {1} photo(s)"),
    ("테더 촬영 폴더 선택…", "Choose Tethered Capture Folder…"),
    ("카메라 셔터 릴리스", "Release Camera Shutter"),
    ("테더 촬영 저장 폴더", "Tethered Capture Folder"),
    ("테더 촬영 저장 폴더: {0}", "Tethered capture folder: {0}"),
    ("카메라에서 촬영하고 파일을 받는 중…", "Capturing and downloading from the camera…"),
    ("Windows 시스템 폴더를 찾지 못했습니다.", "Windows system directory could not be found."),
    ("테더 촬영에는 gphoto2와 원격 촬영을 지원하는 카메라가 필요합니다.", "Tethered capture requires gphoto2 and a camera with remote shutter support."),
    ("촬영을 취소했습니다.", "Capture cancelled."),
    ("카메라 촬영에 실패했습니다.", "Camera capture failed."),
    ("카메라가 제한 시간 안에 응답하지 않았습니다.", "Camera capture timed out."),
    ("카메라에서 받은 사진이 없습니다.", "The camera returned no photos."),
    ("가져올 수 있는 촬영 파일이 없습니다.", "No supported capture files were received."),
    ("피사체 선택", "Select Subject"),
    ("배경 선택", "Select Background"),
    ("개체 선택", "Select Object"),
    ("인물 피부 선택", "Select Portrait Skin"),
    ("사진 안에서 개체를 둘러싸 주세요.", "Drag a rectangle around the object."),
    ("선택 영역을 계산하는 중…", "Computing selection…"),
    ("피사체의 경계를 찾지 못했습니다. 개체를 더 가깝게 둘러싸 주세요.", "No distinct foreground was found. Draw a tighter rectangle around the object."),
    ("피부 영역을 찾지 못했습니다. 인물 사진인지 확인해 주세요.", "No distinct portrait skin region was found."),
    ("경계 검출", "Edge detection"),
    ("경계 검출 + 경계 다듬기", "Edge detection + guided matte"),
    ("피부 검출 + 경계 다듬기", "Skin detection + guided matte"),
    ("프로세스 버전", "Process Version"),
    ("프로세스 3 · 클래식 (호환)", "Process 3 · Classic (Compatible)"),
    ("프로세스 4 · Grainy RS 네이티브", "Process 4 · Grainy RS Native"),
    (
        "하이라이트 복원, 무헤일로 부분 대비(Local Laplacian), 엣지 인식 텍스처·안개 제거를 사용합니다.",
        "Uses highlight reconstruction, halo-free Local Laplacian clarity, and edge-aware texture, dehaze & denoise.",
    ),
    ("{0} 선택 완료 · {1}", "{0} complete · {1}"),
    ("HDR 노출 병합…", "Merge HDR Exposures…"),
    ("평면 파노라마 병합…", "Merge Planar Panorama…"),
    ("사진 병합", "Merge Photos"),
    ("새 사진을 저장했습니다: {0}", "Saved new photo: {0}"),
    ("TIFF 저장 완료 ({0}). 가져오기 실패: {1}", "Saved TIFF ({0}). Import failed: {1}"),
    ("네거티브", "Negative"),
    ("스포이드", "Eyedropper"),
    ("미리보기 {0} × {1} · {2} ms", "Preview {0} × {1} · {2} ms"),
    ("원본 해상도 {0} × {1} · {2} ms", "Full resolution {0} × {1} · {2} ms"),
    ("사진 {0}장을 가져왔습니다.", "Added {0} photos."),
    ("가져올 사진을 찾지 못했습니다.", "No photos found to add."),
    ("내보내는 중… {0}/{1}", "Exporting… {0}/{1}"),
    ("처리하지 못했습니다: {0}", "Could not process: {0}"),
    ("사진 {0}장", "{0} photos"),
    ("사진", "Photos"),
    ("화면 {0}%", "{0}%"),
    ("내보낼 사진이 없습니다.", "No photos to export."),
    ("읽기 전용", "Read-only"),
    ("라이브러리 폴더 열기…", "Open Library Folder…"),
    ("Grainy 라이브러리 읽기 전용으로 열기", "Open the Grainy Library Read-Only"),
    ("디버그 정보 표시", "Show Debug Information"),
    (
        "읽기 전용 · 보정은 이 창에서만 유지되고 저장되지 않습니다.",
        "Read-only · edits stay in this window and are not saved.",
    ),
    ("Grainy 라이브러리를 찾지 못했습니다.", "The Grainy library was not found."),
    ("읽기 전용 라이브러리에는 사진을 가져올 수 없습니다.", "Photos cannot be imported into a read-only library."),
    (
        "Python Grainy의 라이브러리를 읽기 전용으로 열었습니다. 보정은 저장되지 않습니다.",
        "The Python Grainy's library is open read-only. Edits are not saved.",
    ),
    ("선택한 {0}장을 카탈로그에서 제거합니다.", "{0} selected photos will be removed from the catalog."),
    ("예", "Yes"),
    ("아니요", "No"),
    ("원본 파일은 그대로 남습니다.", "The original files stay where they are."),
    ("준비됨", "Ready"),
    ("렌즈 프로파일을 찾았습니다: {0}", "Lens profile found: {0}"),
    ("일치하는 렌즈 프로파일이 없습니다.", "No matching lens profile found."),
    ("일치하는 렌즈 프로파일이 여러 개입니다. 프로파일을 선택하세요.", "Multiple lens profiles match. Choose a profile."),
    ("무손실", "Lossless"),
    ("JPEG XL (품질 85)", "JPEG XL (quality 85)"),
    ("JPEG XL (무손실)", "JPEG XL (lossless)"),
    ("8비트", "8-bit"),
    ("16비트", "16-bit"),
    ("저장", "Save"),
    (
        "밝기 차이가 거의 없어 자동톤을 적용하지 않았습니다.",
        "Auto Tone was not applied: the photo has almost no tonal range.",
    ),
    (
        "렌즈 보정 데이터: Lensfun 프로젝트 및 기여자, CC BY-SA 3.0",
        "Lens correction data: Lensfun project and contributors, CC BY-SA 3.0",
    ),
    ("파이썬 Grainy 라이브러리 가져오기…", "Import the Python Grainy Library…"),
    ("Grainy RS 라이브러리를 연 상태에서 가져오세요.", "Open a Grainy RS library first, then import."),
    ("가져오기·내보내기 완료 후 다시 시도하세요.", "Try again once imports and exports have finished."),
    ("파이썬 Grainy 라이브러리를 찾지 못했습니다.", "The Python Grainy library was not found."),
    ("파이썬 Grainy 라이브러리를 읽는 중…", "Reading the Python Grainy library…"),
    ("파이썬 Grainy 라이브러리에 가져올 사진이 없습니다.", "The Python Grainy library has no photos to import."),
    ("지금 라이브러리(사진 {1}장)를 백업해 두고 파이썬 Grainy 라이브러리(사진 {0}장)로 바꿀까요?\n\n백업은 파일 관리의 '카탈로그 복원'으로 되돌릴 수 있습니다. 파이썬 Grainy의 라이브러리와 원본 사진은 바뀌지 않습니다.", "Back up the current library ({1} photos) and replace it with the Python Grainy library ({0} photos)?\n\nFile management › Restore catalog brings the backup back. The Python Grainy's library and your original photos are not changed."),
    ("파이썬 Grainy 라이브러리의 사진 {0}장을 보정·기록·컬렉션과 함께 가져올까요?\n\n파이썬 Grainy의 라이브러리와 원본 사진은 바뀌지 않습니다.", "Import the {0} photos of the Python Grainy library with their edits, history and collections?\n\nThe Python Grainy's library and your original photos are not changed."),
    ("파이썬 Grainy가 라이브러리를 쓰는 중입니다. 파이썬 Grainy를 닫고 다시 시도하세요.", "The Python Grainy is writing to its library. Close it and try again."),
    ("파이썬 Grainy 라이브러리를 읽지 못했습니다.", "The Python Grainy library could not be read."),
    ("파이썬 Grainy 라이브러리의 사진 {0}장을 가져왔습니다.", "Imported {0} photos from the Python Grainy library."),
    ("이제부터 파이썬 Grainy에서 고친 내용은 옮겨지지 않습니다. 파이썬 Grainy의 라이브러리와 원본 사진은 그대로입니다.", "Edits made in the Python Grainy from now on are not carried over. The Python Grainy's library and your original photos stay as they are."),
    ("파이썬 Grainy에서 쓰던 라이브러리를 가져올까요?", "Import the library you used in the Python Grainy?"),
    ("사진·보정·기록·컬렉션을 그대로 옮겨 옵니다. 파이썬 Grainy의 라이브러리와 원본 사진은 바뀌지 않습니다. 나중에 파일 관리 메뉴에서도 가져올 수 있습니다.", "Photos, edits, history and collections come over as they are. The Python Grainy's library and your original photos are not changed. You can also import it later from the File management menu."),
    ("AI 프로그램(Claude, Codex 등)을 파이썬 Grainy에 연결해 두셨다면, AI 연결 창의 설치 명령을 한 번 다시 실행해야 Grainy RS에 연결됩니다.", "If you connected AI programs (Claude, Codex…) to the Python Grainy, run the install command of the AI Connection window once more to connect them to Grainy RS."),
    ("AI 연결 열기", "Open AI Connection"),
    ("파이썬 Grainy 라이브러리 가져오기", "Import the Python Grainy Library"),
    ("{0}에서 아래 한 줄을 한 번 실행한 뒤 Claude Code를 다시 시작하세요. 확인은 claude mcp list. 예전 grainy 연결(파이썬 Grainy 등)이 있으면 이 연결로 바뀝니다.", "Run the line below once in {0}, then restart Claude Code. Check with claude mcp list. An earlier grainy connection (such as the Python Grainy's) is replaced by this one."),
    ("{0}에서 아래 한 줄을 한 번 실행한 뒤 Codex를 다시 시작하세요. 확인은 codex mcp list. 예전 grainy 연결이 있으면 이 연결로 바뀝니다.", "Run the line below once in {0}, then restart Codex. Check with codex mcp list. An earlier grainy connection is replaced by this one."),
    ("자동 이동 (Auto-Advance)", "Auto-Advance"),
    (
        "자동 이동 켜짐 · 별점·표시·라벨 지정 후 다음 사진으로 이동합니다.",
        "Auto-Advance on · moves to next photo after rating, flag or label.",
    ),
    ("자동 이동 꺼짐", "Auto-Advance off"),
    ("크게 보기 (루페)", "Loupe view"),
    ("보정 전·후 나란히 보기", "Before / After side by side"),
    ("소프트 프루핑 켜기·끄기", "Toggle Soft Proofing"),
    ("흑백 · 컬러 전환", "Toggle Black & White"),
    ("현재 보정 → 선택 사진 동기화", "Sync settings to selected photos"),
    (
        "마스크·복구를 복사할 때는 체크한 항목만 덮어씁니다. 원본 사진에 그 항목이 없으면 대상 사진에서도 지워집니다.",
        "Copying a checked item (Masks or Healing) replaces it on the target photo. If the source has none, that item is cleared.",
    ),
    ("새 컬렉션 만들기", "New collection"),
    ("탐색기·Finder에서 폴더 열기", "Show folder in Explorer / Finder"),
    (
        "자동 이동: 별점·표시·라벨 지정 후 다음 사진으로",
        "Auto-Advance: move to next photo after rating, flag or label",
    ),
    ("전체 선택 · 선택 해제", "Select all · Deselect"),
    ("텍스트", "Text"),
    ("속성", "Attribute"),
    ("필터 바 켜기·끄기", "Toggle Filter Bar"),
    ("검색창으로 이동", "Find / Focus Filter Text"),
    ("필터 켜짐", "Filters on"),
    ("필터 일시 꺼짐", "Filters off"),
    ("상세…", "Advanced…"),
    ("미지정", "Unflagged"),
    ("별점 조건: 이상 / 이하 / 같음", "Rating operator: at least / at most / equal"),
    ("별점 {0}개", "{0} star(s)"),
    ("형식", "File Type"),
    ("날짜", "Date"),
    ("가상 사본", "Virtual copy"),
    ("누락", "Missing"),
    ("전체 (파일명·키워드)", "All (Name · Keywords)"),
    ("검색어 입력…", "Search…"),
    ("모든 날짜", "All Dates"),
    ("모든 카메라", "All Cameras"),
    ("모든 렌즈", "All Lenses"),
    ("모든 형식", "All Types"),
    ("모든 ISO", "All ISO"),
    ("표시:", "Flag:"),
    ("별점:", "Rating:"),
    ("라벨:", "Label:"),
    ("방향:", "Orientation:"),
    ("중복본만 선택", "Select Duplicates"),
    ("모두 선택", "Select All"),
    ("선택 해제", "Clear Selection"),
    ("{0}개 선택됨", "{0} selected"),
    ("라이브러리에서 선택", "Select in Library"),
    ("[새 컬렉션 만들기…]", "[Create new collection…]"),
    ("중복 파일", "Duplicates"),
    ("{0}장을 라이브러리에서 선택했습니다.", "Selected {0} photo(s) in Library."),
    ("{0}장을 제외 표시했습니다.", "Flagged {0} photo(s) as rejected."),
    ("{0}장을 컬렉션에 추가했습니다.", "Added {0} photo(s) to collection."),
    ("중복 사진을 추가할 컬렉션", "Collection to add duplicates to"),
    ("외부 편집기로 편집", "Edit In"),
    ("외부 편집기 설정…", "External Editors…"),
    ("외부 편집기 설정", "External Editors"),
    ("외부 편집기 선택", "Select External Editor"),
    (
        "원본 옆에 TIFF 사본을 내보내고 편집기에서 저장하면 자동으로 가져와 원본과 스택으로 묶습니다.",
        "Exports a TIFF copy beside the original and automatically imports and stacks it when saved.",
    ),
    ("편집기 추가", "Add Editor"),
    ("(새 편집기)", "(New Editor)"),
    ("{0} (기본)", "{0} (Primary)"),
    ("프로그램 경로", "Application Path"),
    ("찾아보기…", "Browse…"),
    ("응용 프로그램", "Applications"),
    ("외부 편집기 실행 파일 경로를 입력해 주세요.", "Please enter the path to the external editor application."),
    ("외부 편집기 설정을 저장했습니다.", "Saved external editor settings."),
    ("외부 편집기가 설정되어 있지 않습니다.", "No external editor is configured."),
    ("외부 편집기 경로를 설정해 주세요.", "Please configure the external editor path."),
    ("{0}용 파일 준비 중…", "Preparing copy for {0}…"),
    ("외부 편집기를 실행하지 못했습니다: {0}", "Could not launch external editor: {0}"),
    ("{0}에서 여는 중… ({1})", "Opening in {0}… ({1})"),
    ("외부 편집본 가져오는 중…", "Importing external edit…"),
    (
        "외부 편집본을 가져와 원본과 스택으로 묶었습니다: {0}",
        "Imported external edit and stacked with original: {0}",
    ),
    ("외부 편집본을 가져왔습니다: {0}", "Imported external edit: {0}"),
    ("외부 편집본 변경을 반영했습니다: {0}", "Updated preview from external edit: {0}"),
    // ---- Consolidated from commands/files.rs ----
    (
        "원본 파일은 휴지통으로 이동하며 같은 원본의 가상 사본도 제거됩니다.",
        "The original files go to the Recycle Bin, and virtual copies of the same originals are removed too.",
    ),
    (
        "프로파일 중복과 빈 공간을 정리합니다.\n원본 사진은 그대로 유지합니다. 취소 후에도 다시 시작할 수 있습니다.",
        "Duplicate profiles and empty space are cleaned up.\nOriginal photos stay as they are. You can start again after cancelling.",
    ),
    (
        "진행 중인 사진 처리 작업이 끝난 뒤 최적화를 시작하세요.",
        "Start the optimization after the running photo jobs finish.",
    ),
    ("왼쪽에서 누락된 폴더를 선택하세요.", "Choose the missing folder on the left."),
    ("왼쪽에서 이동할 사진 폴더를 선택하세요.", "Choose the photo folder to move on the left."),
    ("파일 이름에 경로나 특수문자를 넣을 수 없습니다.", "File names cannot contain paths or special characters."),
    ("가져오기·내보내기 완료 후 복원하세요.", "Restore after the import or export has finished."),
    ("그룹 {0} · {1}개", "Group {0} · {1} files"),
    ("갱신 완료", "Updated"),
    ("최신", "Up to date"),
    ("제거됨", "Removed"),
    ("변경됨 · 다시 확인", "Changed · check again"),
    ("정리한 기록: {0}개 · 보관한 프로파일: {1}개", "Records cleaned: {0} · profiles kept: {1}"),
    ("카탈로그: {0} → {1} MiB (백업 제외)", "Catalog: {0} → {1} MiB (backups excluded)"),
    ("무결성: {0}", "Integrity: {0}"),
    ("자동 백업: {0}", "Automatic backup: {0}"),
    ("확인이 필요한 기록:", "Records to check:"),
    // ---- Consolidated from commands/lens.rs ----
    ("렌즈 데이터베이스를 읽는 중…", "Reading the lens database…"),
    (
        "렌즈 데이터베이스(lensfun)를 찾지 못했습니다. 폴더: {0}",
        "The lens database (lensfun) was not found. Folder: {0}",
    ),
    // ---- Consolidated from commands/lightroom.rs ----
    (
        "사진과 분류를 가져옵니다. 기존 Luma 사진은 별도 사본으로 보존합니다.\n지원하는 스마트 규칙을 연결하고, 보정값·이력 변환 여부를 다음 화면에서 선택합니다.",
        "Photos and their labels are imported. Photos already in the library are kept, and changed ones come in as separate copies.\nSupported smart rules are linked; whether edits and history are converted is chosen on the next screen.",
    ),
    (
        "사진과 가상 사본 {0}개를 확인했습니다.\n\n별점·선택 표시·색 라벨·계층 키워드·IPTC·컬렉션과 폴더 스택을 가져옵니다.\n기존 Luma 보정과 분류를 덮어쓰지 않으며, 변경된 Lightroom 기록은 새 사본으로 가져옵니다.\n\n지원하는 스마트 컬렉션은 사진의 현재 분류·메타데이터로 검색합니다. 지원하지 않는 조건이 포함되면 전체 규칙을 보관하고 일반 컬렉션으로 가져옵니다.\n\n아래 선택을 켜면 지원하는 보정값·이력·스냅샷도 변환합니다. Luma와 Adobe의 현상 방식이 달라 같은 모습은 보장되지 않습니다. 변환하지 못한 항목은 결과에 표시하고 원문을 보관합니다.\n\n누락된 원본은 참조 경로로 등록됩니다. 가져오기를 진행할까요?",
        "Found {0} photos and virtual copies.\n\nRatings, picks, colour labels, keyword hierarchies, IPTC, collections and folder stacks are imported.\nEdits and labels already in the library are not overwritten; Lightroom records that changed come in as new copies.\n\nSupported smart collections search the photos' current labels and metadata. When a rule has conditions that are not supported, the whole rule is kept and the collection comes in as a regular one.\n\nTurn on the option below to convert supported edits, history and snapshots as well. Grainy and Adobe develop photos differently, so the same look is not guaranteed. What cannot be converted is listed in the result and kept as it was.\n\nMissing originals are registered by their paths. Start the import?",
    ),
    ("안전 백업 만드는 중", "Making a safety backup"),
    ("Lightroom 기록 읽는 중", "Reading the Lightroom records"),
    ("사진 분류 가져오는 중", "Importing the photos and their labels"),
    ("컬렉션과 스택 정리 중", "Arranging collections and stacks"),
    (
        "진행 중인 사진 처리 작업이 끝난 뒤 가져오기를 시작하세요.",
        "Start the import after the running photo jobs finish.",
    ),
    (
        "가져오기를 취소했습니다. 이번에 추가한 기록은 모두 되돌렸습니다.",
        "The import was cancelled. Every record it added was rolled back.",
    ),
    ("추가 {0}장 · 이미 가져온 사진 {1}장 · 제외 {2}장", "Added {0} · already imported {1} · left out {2}"),
    ("추가한 컬렉션 {0}개 · 동적 스마트 컬렉션 {1}개", "Collections added {0} · dynamic smart collections {1}"),
    ("기존 Luma 사진의 보정과 분류는 유지했습니다.", "Edits and labels of the photos already in the library were kept."),
    ("사진 원본과 Lightroom 카탈로그는 수정하지 않았습니다.", "The original photos and the Lightroom catalog were not changed."),
    ("보정 변환 {0}장 · 이력 {1}개 · 스냅샷 {2}개", "Edits converted {0} · history steps {1} · snapshots {2}"),
    (
        "보정값은 Luma의 현상 방식으로 적용하므로 Adobe 결과와 색·명암·효과 강도가 다를 수 있습니다.",
        "The edits are applied with Grainy's own processing, so colours, tones and effect strengths can differ from Adobe's.",
    ),
    ("확인이 필요한 항목:", "Items to check:"),
    ("미변환 보정: {0}", "Edit not converted: {0}"),
    ("스마트 규칙 보관 이유: {0}", "Smart rules kept because: {0}"),
    ("• {0}: {1}개", "• {0}: {1}"),
    ("안전 백업: {0}", "Safety backup: {0}"),
    ("Adobe 현상값 보관 (Luma 보정으로 변환하지 않음)", "Adobe develop settings kept (not converted to edits)"),
    ("Adobe 보정 이력 보관 (실행 취소 이력으로 변환하지 않음)", "Adobe edit history kept (not converted to undo history)"),
    ("Adobe 스냅샷 보관 (Luma 스냅샷으로 변환하지 않음)", "Adobe snapshots kept (not converted to snapshots)"),
    ("컬렉션별 스택 정보 보관 (전역 스택으로 변환하지 않음)", "Per-collection stacks kept (not converted to stacks)"),
    ("키워드 동의어 보관 (검색 키워드로 변환하지 않음)", "Keyword synonyms kept (not converted to search keywords)"),
    ("스마트 컬렉션의 규칙 보관 (동적 검색은 적용하지 않음)", "Smart collection rules kept (no live search)"),
    ("순환 키워드 계층 표시 제외", "Keywords in a circular hierarchy left out"),
    ("구분 문자가 포함된 키워드 표시 제외", "Keywords containing a separator left out"),
    ("부모를 찾지 못한 키워드", "Keywords whose parent was not found"),
    ("경로 또는 파일 형식 미지원 사진 제외", "Photos with an unsupported path or format left out"),
    ("원본 연결을 확인할 수 없는 가상 사본 제외", "Virtual copies whose original cannot be confirmed left out"),
    ("순환 컬렉션 계층을 최상위에 배치", "Collections in a circular hierarchy placed at the top"),
    ("가져올 수 없는 컬렉션 사진 참조", "Collection entries of photos that could not be imported"),
    ("기존 Luma 사진이 포함된 스택 유지", "Stacks with photos already in the library kept as they were"),
    ("연결이 없는 스택 참조 제외", "Stack entries without a stack left out"),
    ("읽을 수 없는 보정 상태 (원문만 보관)", "Edit states that cannot be read (kept as they were)"),
    ("변환 가능한 보정 항목이 없는 상태 (원문만 보관)", "Edit states with nothing to convert (kept as they were)"),
    (
        "현재 보정 상태가 여러 개인 사진 (현재 보정은 원문만 보관)",
        "Photos with more than one current edit state (the current edits kept as they were)",
    ),
    // ---- Consolidated from startup.rs ----
    ("카탈로그를 찾지 못했습니다.", "The catalog was not found."),
    ("업데이트할 수 있는 설치본이 아닙니다.", "This is not an installation that can update itself."),
    ("이 빌드에서는 네트워크 기능을 쓸 수 없습니다.", "Network access is not available in this build."),
    ("이 빌드에서는 업데이트를 내려받을 수 없습니다.", "Updates cannot be downloaded in this build."),
    // ---- Previously untranslated grainy-app UI, history, dialog & error strings ----
    ("라이브러리 폴더 열기", "Open Library Folder"),
    ("이 폴더 {0}장 · 하위 폴더 포함 {1}장", "{0} in this folder · {1} including subfolders"),
    ("원본의 색", "Original color"),
    ("Adobe 프리셋", "Adobe preset"),
    ("부분 선택 색상", "Local point color"),
    ("일괄 {0}을 취소했습니다. 변경한 사진은 없습니다.", "Cancelled batch {0}. No photos were changed."),
    ("사진별 {0}을 계산하는 중…", "Computing {0} per photo…"),
    ("일반 컬렉션을 먼저 만들어 주세요.", "Create a regular collection first."),
    ("휴지통으로 옮기지 못했습니다: {0}", "Could not move to Trash: {0}"),
    ("Luma 렌즈 프로파일이 아닙니다.", "Not a Grainy lens profile."),
    ("프로파일 보정값이 범위를 벗어났습니다.", "Profile correction values are out of range."),
    ("이름 없는 상태", "Untitled state"),
    (" · 일부 항목 변환", " · partially converted"),
    (
        "저장된 데이터의 크기 또는 문자 형식을 확인할 수 없습니다.",
        "Could not verify the size or encoding of the stored data.",
    ),
    ("이름 없는 컬렉션", "Untitled collection"),
    ("스마트 규칙 원문이 없거나 여러 개입니다.", "Smart rule source is missing or ambiguous."),
    (" · 스마트 규칙 보관", " · smart rule preserved"),
    ("Luma 카탈로그 자신은 가져올 수 없습니다.", "Cannot import Grainy's own catalog."),
    ("이 Lightroom 카탈로그 구조는 지원하지 않습니다: {0}", "This Lightroom catalog structure is not supported: {0}"),
    (" · Lightroom 사본", " · Lightroom copy"),
    ("변환 가능한 프리셋 보정이 없습니다.", "No convertible preset adjustments found."),
    ("대상 렌즈가 달라 프로파일을 적용하지 않았습니다. ", "Skipped lens profile because the target lens differs. "),
    (
        "Luma 보정값이 들어 있는 프리셋이 아닙니다. Adobe 현상값은 직접 호환되지 않습니다.",
        "This preset does not contain Grainy adjustments. Adobe develop settings are not directly compatible.",
    ),
    ("3×3 유한 행렬이 필요합니다.", "A finite 3×3 matrix is required."),
    ("민감도는 1–100 사이여야 합니다.", "Sensitivity must be between 1 and 100."),
    ("먼지 크기는 2–160 px 범위에서 최소 ≤ 최대여야 합니다.", "Dust size must be 2–160 px with minimum ≤ maximum."),
    ("먼지 종류를 선택하세요.", "Please choose a dust polarity."),
    ("흠집 최대 굵기는 2–40 px 사이여야 합니다.", "Maximum scratch width must be between 2 and 40 px."),
    (
        "분석 중 원본 파일이 바뀌었습니다. 사진을 다시 열어 주세요.",
        "The original file changed during analysis. Please reopen the photo.",
    ),
    ("옅은 점 · {0}", "Soft spot · {0}"),
    ("긴 흠집 · {0}", "Long scratch · {0}"),
    ("추가 확인 · {0}", "Needs review · {0}"),
    (" · 자동 후보는 최대 {0}개까지 확인할 수 있습니다.", " · Up to {0} automatic candidates can be shown."),
    ("{0} · 일부 표시", "{0} · partial"),
    ("{0} {1}장", "{0} {1}"),
    ("검토를 불러오지 못했습니다: {0}", "Could not load review: {0}"),
    ("분석 중 원본이 바뀌었습니다. 다시 검출해 주세요.", "The original changed during analysis. Please detect again."),
    ("카탈로그에서 사진을 찾을 수 없습니다.", "Photo not found in catalog."),
    ("먼지 감지는 사진에서 사용할 수 있습니다.", "Dust detection is available for photos only."),
    (
        "원본 파일이 없거나 바뀌었습니다. 해당 사진을 다시 검출해 주세요.",
        "Original file is missing or changed. Please detect that photo again.",
    ),
    ("라이브러리에서만 할 수 있습니다.", "This action is only available in a library."),
    ("먼지 검토 저장 트랜잭션이 없습니다.", "No active dust review save transaction."),
    ("다른 저장 작업이 진행 중입니다.", "Another save operation is already in progress."),
    ("저장된 먼지 좌표가 올바르지 않습니다.", "Saved dust coordinates are invalid."),
    ("저장된 먼지 선택이 올바르지 않습니다.", "Saved dust selection is invalid."),
    ("저장된 검토 상태가 올바르지 않습니다.", "Saved review state is invalid."),
    ("저장된 사진 정보가 올바르지 않습니다.", "Saved photo information is invalid."),
    ("저장된 먼지 후보가 올바르지 않습니다.", "Saved dust candidates are invalid."),
    ("저장된 제거 선택이 올바르지 않습니다.", "Saved removal selection is invalid."),
    ("저장된 검토 목록이 올바르지 않습니다.", "Saved review list is invalid."),
    ("저장된 후보 선택이 올바르지 않습니다.", "Saved candidate selection is invalid."),
    ("저장된 후보 선택이 중복됐습니다.", "Saved candidate selection contains duplicates."),
    ("검토한 후보와 제거 선택이 일치하지 않습니다.", "Reviewed candidates do not match the removal selection."),
    ("저장된 복구 방식이 올바르지 않습니다.", "Saved repair method is invalid."),
    ("이 사진의 검토 내용이 저장 한도를 넘었습니다.", "The review data for this photo exceeds the storage limit."),
    ("저장된 검토 파일이 손상됐습니다.", "Saved review file is corrupted."),
    (
        "다른 창에서 검토 작업이 바뀌었습니다. 저장한 작업을 다시 열어 주세요.",
        "The review session was modified in another window. Please reopen the saved session.",
    ),
    ("저장된 검토 목록이 바뀌었습니다. 다시 열어 주세요.", "The saved review list has changed. Please reopen it."),
    ("이 버전에서 읽을 수 없는 검토 작업입니다.", "This review session cannot be read by this version."),
    ("저장된 작업 대상이 올바르지 않습니다.", "Saved job target is invalid."),
    ("저장된 폴더가 올바르지 않습니다.", "Saved folder is invalid."),
    ("저장된 사진 목록이 올바르지 않습니다.", "Saved photo list is invalid."),
    ("저장된 작업 대상이 일치하지 않습니다.", "Saved job target does not match."),
    ("저장된 검토 목록 순서가 올바르지 않습니다.", "Saved review list order is invalid."),
    ("검토 정보가 일치하지 않습니다.", "Review information does not match."),
    (
        "저장된 검토 내용이 손상됐습니다. 이 사진을 다시 검출해 주세요.",
        "Saved review data is corrupted. Please detect this photo again.",
    ),
    (
        "다른 창에서 검토 작업이 바뀌었습니다. 목록을 다시 열어 주세요.",
        "The review session was modified in another window. Please reopen the list.",
    ),
    ("검색 결과에서 실제 렌즈 항목을 선택해 주세요.", "Please select a lens entry from the search results."),
    (
        "검색 결과에서 카메라를 선택하거나 직접 입력 항목을 선택해 주세요.",
        "Please select a camera from the search results or choose manual entry.",
    ),
    ("DCP가 4MB를 초과합니다.", "DCP file exceeds 4 MB."),
    ("프로파일이 변경되었습니다. 목록을 다시 검색하세요.", "Profile has changed. Please rescan the list."),
    ("현재 카메라와 다른 프로파일입니다.", "This profile is for a different camera."),
    ("프로파일을 읽을 수 없습니다. {0}", "Could not read profile. {0}"),
    ("목록을 다시 검색하세요.", "Please rescan the list."),
    (" · ISO {0}개 기준", " · {0} ISO anchors"),
    ("ISO 기준 사진은 2–64장으로 선택하세요.", "Select between 2 and 64 photos as ISO anchors."),
    (
        "바디별 ISO 기본값에는 같은 일련번호의 사진만 선택하세요.",
        "Select photos with the same camera serial number for body-specific ISO defaults.",
    ),
    ("서로 다른 ISO의 RAW 사진을 두 장 이상 선택하세요.", "Select at least two RAW photos with different ISOs."),
    ("같은 카메라 모델의 사진을 선택하세요.", "Select photos from the same camera model."),
    ("ISO를 읽을 수 있는 RAW 사진만 선택하세요.", "Select only RAW photos with readable ISO metadata."),
    ("ISO 보정값이 유효하지 않습니다.", "ISO adjustment values are invalid."),
    (
        "같은 ISO에 서로 다른 보정값이 있습니다. 기준 사진을 한 장씩 선택하세요.",
        "Conflicting adjustments at the same ISO. Select one reference photo per ISO.",
    ),
    ("서로 다른 ISO가 두 개 이상 필요합니다.", "At least two distinct ISO values are required."),
    ("기본값 적용 대상이 잘못되었습니다.", "Invalid default rule scope."),
    ("카메라 모델을 읽을 수 없습니다.", "Could not read camera model."),
    ("이 RAW에서 바디 일련번호를 읽을 수 없습니다.", "Could not read body serial number from this RAW file."),
    ("저장할 보정 항목을 선택하세요.", "Select at least one adjustment group to save."),
    ("현재 카메라와 다른 DCP입니다.", "This DCP is for a different camera."),
    ("모니터: {0}", "Monitor: {0}"),
    ("적용 프로파일: {0}", "Active profile: {0}"),
    ("지원하지 않는 화면 색상 모드입니다.", "Unsupported display colour mode."),
    ("앱의 화면 색상 보정이 꺼져 있습니다.", "Display colour management is turned off."),
    ("직접 선택한 화면 프로파일입니다.", "Custom display profile selected."),
    (
        "현재 화면은 sRGB로 표시합니다. 파일을 다시 선택하거나 자동 모드를 사용하세요.",
        "Displaying in sRGB for now. Choose the file again or switch to Automatic mode.",
    ),
    ("RGB ICC 프로파일을 선택하세요.", "Please select an RGB ICC profile."),
    ("화면용 RGB ICC 프로파일을 선택하세요.", "Please select a display RGB ICC profile."),
    ("ICC 색상 변환 결과가 올바르지 않습니다.", "ICC colour conversion result is invalid."),
    ("16MB 이하의 모니터 ICC 프로파일을 선택하세요.", "Please select a monitor ICC profile of 16 MB or less."),
    ("화면 색상 모드를 확인하세요.", "Please check the display colour mode."),
    ("ICC 프로파일 파일을 선택하세요.", "Please select an ICC profile file."),
    ("일괄 보정 대상이 올바르지 않습니다.", "Invalid batch edit target."),
    ("가상 사본은 라이브러리에서만 만들 수 있습니다.", "Virtual copies can only be created in a library."),
    ("스택과 스냅샷은 라이브러리에서만 쓸 수 있습니다.", "Stacks and snapshots are only available in a library."),
    (" 사본", " Copy"),
    ("취소했습니다.", "Cancelled."),
    ("사진 안쪽의 색을 골라 주세요.", "Please pick a colour inside the photo."),
    ("선택한 마스크의 영역 안쪽을 클릭해 주세요.", "Please click inside the selected mask area."),
    (
        "마스크를 켜고 선택 영역 안쪽의 색을 골라 주세요.",
        "Enable the mask and pick a colour inside the selected area.",
    ),
    ("선택 표시 후 다음 사진", "Pick and advance to next photo"),
    ("제외 표시 후 다음 사진", "Reject and advance to next photo"),
    ("표시 해제 후 다음 사진", "Unflag and advance to next photo"),
    ("별점 0–5 후 다음 사진", "Rate 0–5 stars and advance to next photo"),
    ("색 라벨 후 다음 사진", "Set colour label and advance to next photo"),
    // ---- History commit labels not in grainy-i18n ----
    ("보정 변경", "Edit change"),
    ("먼지 일괄 제거", "Batch dust removal"),
    ("흑백 / 컬러 전환", "Toggle B&W / Color"),
    ("사진 회전", "Rotate photo"),
    ("사진 반전", "Flip photo"),
    ("크롭·수평 초기화", "Reset crop & straighten"),
    ("RAW 기본 현상", "RAW default develop"),
    // ---- Lower-crate UI & error strings not in grainy-i18n ----
    ("카메라를 선택해 주세요.", "Please select a camera."),
    ("사진에 렌즈 이름이 없습니다. 사용한 렌즈를 선택해 주세요.", "No lens name in metadata. Please select the lens used."),
    ("센서 크기·초점 거리·조리개·촬영 거리를 확인해 주세요.", "Check sensor size, focal length, aperture and distance."),
    ("렌즈 후보를 확인해 주세요.", "Please check the matching lens candidates."),
    ("렌즈 보정 데이터가 올바르지 않습니다.", "Lens correction data is invalid."),
    ("렌즈 프로파일 하나가 필요합니다.", "A single lens profile is required."),
    ("렌즈 보정 데이터를 읽지 못했습니다.", "Could not read lens correction data."),
    ("초점 거리가 선택한 렌즈 범위를 벗어났습니다.", "Focal length is outside the selected lens range."),
    ("사진 방향 정보가 올바르지 않습니다.", "Photo orientation metadata is invalid."),
    ("이 촬영 조건에서 사용할 보정 데이터가 없습니다.", "No correction data available for these shooting conditions."),
    ("초점 거리 정보가 없습니다. 촬영 조건을 입력해 주세요.", "No focal length metadata. Please enter shooting details."),
    ("대상 카메라와 렌즈의 호환 정보를 확인해 주세요.", "Check compatibility between the target camera and lens."),
    ("대상 카메라의 센서 크기를 확인해 주세요.", "Check the sensor size of the target camera."),
    ("초점 거리 정보가 없어 복사한 촬영 조건을 사용합니다.", "No focal length metadata; using copied shooting conditions."),
    ("조리개 정보 없음: 주변광량 보정 제외", "No aperture info: vignetting correction skipped"),
    ("내장 ICC 프로파일을 작업 색공간으로 변환하지 못했습니다.", "Could not convert embedded ICC profile to working space."),
    ("동영상 파일은 지원하지 않습니다.", "Video files are not supported."),
    ("원본 파일에는 덮어쓸 수 없습니다.", "Cannot overwrite the original file."),
    ("HDR AVIF를 저장하려면 사진의 HDR 모드를 켜 주세요.", "Enable HDR mode on the photo to export HDR AVIF."),
    ("HDR TIFF를 저장하려면 사진의 HDR 모드를 켜 주세요.", "Enable HDR mode on the photo to export HDR TIFF."),
    ("Windows 모니터 이름을 확인할 수 없습니다.", "Could not identify Windows monitor name."),
    ("모니터 정보를 읽을 수 없습니다.", "Could not read monitor information."),
    ("Windows 색상 프로파일을 읽을 수 없습니다.", "Could not read Windows colour profile."),
    ("모니터 프로파일 경로가 너무 깁니다.", "Monitor profile path is too long."),
    (
        "Windows 색상 프로파일이 변경 중입니다. 다시 확인해 주세요.",
        "Windows colour profile is changing. Please check again.",
    ),
    ("모니터 프로파일이 너무 큽니다.", "Monitor profile file is too large."),
    ("다른 카메라용 DCP는 제외했습니다.", "Skipped DCP profile for a different camera."),
    ("ISO가 없어 저장된 기본 보정값을 사용했습니다.", "No ISO metadata; used saved default adjustments."),
    ("화면 배율", "UI Scale"),
    ("화면 배율 ({0}%)", "UI Scale ({0}%)"),
    ("화면 배율 {0}%", "UI Scale {0}%"),
    ("화면 배율 크게", "Zoom UI In"),
    ("화면 배율 작게", "Zoom UI Out"),
    ("화면 배율 원래대로 (100%)", "Reset UI Scale (100%)"),
    ("기본값", "Default"),
    ("{0} 패널 켜기·끄기", "Toggle {0} panel"),
    // ---- Professional export options & presets ----
    ("내보내기 프리셋", "Export preset"),
    ("사용자 지정", "Custom"),
    ("새로 저장", "Save New"),
    ("이름 변경", "Rename"),
    ("새 프리셋 이름", "New preset name"),
    ("여러 프리셋으로 한 번에 내보내기", "Export with multiple presets"),
    ("프리셋 {0}개로 저장", "Export ({0} presets)"),
    ("내보내기 프리셋을 저장했습니다.", "Export preset saved."),
    ("프리셋 이름을 변경했습니다.", "Export preset renamed."),
    ("프리셋을 삭제했습니다. 내보낸 파일은 그대로 유지됩니다.", "Preset deleted. Exported files are untouched."),
    ("프리셋만 삭제하며 이미 내보낸 파일은 건드리지 않습니다.", "Deletes only the preset; already exported files are never touched."),
    ("저장된 내보내기 프리셋 형식을 읽을 수 없습니다.", "Cannot edit the stored export preset format."),
    ("기본 프리셋은 삭제할 수 없습니다.", "Built-in presets cannot be deleted."),
    ("내보낼 프리셋을 하나 이상 선택해 주세요.", "Select at least one export preset."),
    (
        "체크한 프리셋을 모두 순서대로 한 번에 내보냅니다. 각 프리셋의 형식·크기·이름 규칙이 적용됩니다.",
        "Exports all checked presets in one run, applying each preset's format, size and naming.",
    ),
    ("웹용 JPEG (2048px)", "Web JPEG (2048px)"),
    ("내장", "Built-in"),
    ("웹용 JPEG (500 KB 제한)", "Web JPEG (500 KB max)"),
    ("원본 크기 JPEG", "Full-Size JPEG"),
    ("인쇄용 16비트 TIFF (ZIP)", "Print 16-bit TIFF (ZIP)"),
    ("보관용 16비트 TIFF (LZW)", "Archival 16-bit TIFF (LZW)"),
    ("저장 위치 및 파일 이름", "Destination & Naming"),
    ("파일 형식 및 크기", "Format & Sizing"),
    ("{0} (건너뛰기)", "{0} (skipped)"),
    ("내보내기 폴더를 읽을 수 없습니다.", "Cannot read the export folder."),
    ("예시: {0}", "Example: {0}"),
    ("파일 이름 규칙을 확인해 주세요.", "Please check the filename pattern."),
    ("번호 붙이기 (안전)", "Add number (safe)"),
    ("건너뛰기", "Skip existing"),
    (
        "원본 사진 목록을 읽을 수 없습니다: {0}",
        "Could not read the original photos list: {0}",
    ),
    (
        "원본 사진 목록에 올바르지 않은 경로가 있습니다.",
        "The catalog contains an invalid original photo path.",
    ),
    ("원본 사진에는 덮어쓸 수 없습니다.", "Cannot overwrite an original photo."),
    ("원본 사진의 XMP 파일에는 덮어쓸 수 없습니다.", "Cannot overwrite an original photo's .xmp sidecar."),
    ("내보내기에 사용하는 입력 파일에는 덮어쓸 수 없습니다.", "Cannot overwrite an input file used by this export."),
    ("기존 파일에는 덮어쓸 수 없습니다.", "Cannot overwrite an existing file."),
    (
        "함께 있는 XMP 파일이 안전한 일반 파일이 아니어서 덮어쓰지 않았습니다.",
        "Not overwritten: .xmp sidecar is not a safe regular file.",
    ),
    (
        "대상 파일을 확인할 수 없어 덮어쓰지 않았습니다.",
        "Not overwritten: could not verify destination file.",
    ),
    (
        "두 사진의 내보내기 파일 이름이 겹칩니다. 파일 이름 규칙에 원본 이름이나 순번 토큰을 넣어 주세요.",
        "Two exported photos resolved to the same filename. Include the stem or sequence number token in the naming pattern.",
    ),
    (
        "여러 프리셋의 내보내기 파일 이름이 겹칩니다. 프리셋마다 다른 파일 이름 규칙이나 하위 폴더를 지정해 주세요.",
        "Multiple presets resolved to the same filename. Use distinct naming patterns or subfolders.",
    ),
    (
        "선택한 내보내기 폴더 바깥으로는 저장할 수 없습니다.",
        "Cannot export outside the chosen export folder.",
    ),
    ("하위 폴더에는 심볼릭 링크를 사용할 수 없습니다.", "Subfolder cannot be a symbolic link or junction."),
    (
        "하위 폴더 경로에 이미 같은 이름의 파일이 있습니다.",
        "A file with the same name as the subfolder already exists.",
    ),
    (
        "하위 폴더는 선택한 내보내기 폴더 안에 있어야 합니다.",
        "Subfolder must stay inside the chosen export folder.",
    ),
    ("이름 세부 설정", "Naming options"),
    ("설정됨", "Configured"),
    ("토큰 추가", "Insert token"),
    ("사용자 텍스트", "Custom text"),
    ("예: 서울여행, 클라이언트명", "e.g. Trip, ClientName"),
    ("시작 번호", "Start number"),
    ("하위 폴더", "Subfolder"),
    ("선택 사항 (예: web)", "Optional (e.g. web)"),
    ("원본 파일과 Grainy XMP 보정 설정을 그대로 복사합니다.", "Copies the original file with its Grainy XMP edit settings."),
    ("TIFF 압축", "TIFF compression"),
    ("없음 (무압축)", "None (uncompressed)"),
    ("LZW (무손실)", "LZW (lossless)"),
    ("ZIP / Deflate (무손실)", "ZIP / Deflate (lossless)"),
    ("파일 크기 제한", "Limit file size"),
    ("출력 선명화", "Output sharpening"),
    ("끔", "Off"),
    ("원본 복사에서 사용 불가", "Unavailable for Original"),
    (
        "원본 + 설정 형식은 픽셀을 다시 렌더링하지 않으므로 출력 선명화를 사용할 수 없습니다.",
        "Output sharpening is disabled for Original + Settings because pixels are not re-rendered.",
    ),
    ("대상 매체", "Sharpen for"),
    ("화면", "Screen"),
    ("무광 용지", "Matte paper"),
    ("유광 용지", "Glossy paper"),
    ("강도", "Amount"),
    ("약하게", "Low"),
    ("보통", "Standard"),
    ("강하게", "High"),
    ("인쇄 해상도", "Print resolution"),
    ("크기 조정 후 해상도에 맞춰 자동 조절됩니다.", "Applied after resizing and scaled to print resolution."),
    ("크기 조정 후 최종 픽셀 크기에 맞춰 적용됩니다.", "Applied after resizing and scaled to output pixel size."),
    ("워터마크", "Watermark"),
    ("워터마크 종류", "Watermark type"),
    ("PNG 이미지", "PNG image"),
    (
        "원본 + 설정 형식은 원본 파일을 그대로 복사하므로 워터마크를 넣을 수 없습니다.",
        "Watermarks are disabled for Original + Settings because the original file is copied unchanged.",
    ),
    ("워터마크 문구", "Watermark text"),
    ("예: © 2026 이름", "e.g. © 2026 Name"),
    ("글꼴", "Font"),
    ("다른 프리셋의 이름이나 ID와 겹치지 않는 이름을 입력해 주세요.", "Choose a name that differs from other preset names and IDs."),
    ("프리셋 이름을 입력해 주세요.", "Enter a preset name."),
    ("프리셋 이름은 80자 이내로 입력해 주세요.", "Use at most 80 characters for the preset name."),
    ("프리셋 이름에 제어 문자를 사용할 수 없습니다.", "Preset names cannot contain control characters."),
    ("품질 {1} 이상에서는 JPEG 파일 크기 제한({0} KB)을 맞출 수 없습니다.", "JPEG file-size limit ({0} KB) cannot be met at quality {1} or higher"),
    ("워터마크 색상을 #RRGGBB 형식으로 입력해 주세요.", "Enter the watermark color as #RRGGBB."),
    ("대체 글꼴은 기기마다 다릅니다.", "Fallback fonts vary by device."),
    ("밝은 회색", "Light gray"),
    ("따뜻한 금색", "Warm gold"),
    ("PNG 파일", "PNG file"),
    ("투명 배경 PNG 로고", "PNG logo with transparency"),
    ("PNG 선택", "Choose PNG"),
    ("워터마크 PNG 파일 선택", "Choose watermark PNG"),
    ("위치 및 크기", "Placement & Size"),
    ("상대 크기", "Size"),
    ("불투명도", "Opacity"),
    ("여백", "Inset"),
    (
        "출력 색공간(HDR 포함)에 맞춰 워터마크 색상을 자동 변환합니다.",
        "Colour-managed into every output space, including HDR.",
    ),
    ("고급 옵션", "Advanced options"),
    ("흑백 자동", "Auto B&W"),
    ("디더링", "Dither"),
    ("모두 끔", "All off"),
    (
        "파일 이름 규칙이 올바르지 않습니다. 허용된 토큰과 유효한 파일 이름 문자만 사용하세요.",
        "Invalid filename pattern. Use allowed tokens and valid filename characters only.",
    ),
    (
        "사용자 텍스트에 사용할 수 없는 파일 이름 문자가 포함되어 있습니다.",
        "Custom text contains invalid filename characters.",
    ),
    (
        "하위 폴더는 경로 구분자 없는 한 단계 폴더 이름만 입력할 수 있습니다.",
        "Subfolder must be a single folder name without path separators.",
    ),
    ("시작 번호는 1에서 999999 사이여야 합니다.", "Start number must be between 1 and 999999."),
    ("JPEG 파일 크기 제한은 1~1000000 KB 사이여야 합니다.", "JPEG file-size limit must be between 1 and 1000000 KB."),
    ("인쇄 해상도는 72~1200 PPI 사이여야 합니다.", "Print resolution must be between 72 and 1200 PPI."),
    (
        "워터마크 텍스트와 크기·불투명도 값을 확인해 주세요.",
        "Please check watermark text, size and opacity values.",
    ),
    (
        "워터마크 PNG 파일을 선택하고 크기·불투명도 값을 확인해 주세요.",
        "Please choose a watermark PNG file and check size and opacity values.",
    ),
    ("워터마크 설정이 올바르지 않습니다.", "Invalid watermark settings."),
    ("선택한 워터마크 PNG 파일을 찾을 수 없습니다.", "The selected watermark PNG file could not be found."),
    ("워터마크 이미지는 올바른 PNG 파일이어야 합니다.", "The watermark image must be a valid PNG file."),
    (
        "파일이나 메타데이터가 변경되어 대기 중인 초기화를 취소했습니다.",
        "Cancelled the waiting reset because the file or metadata changed.",
    ),
    (
        "파일이나 메타데이터가 변경되어 대기 중인 초기화 {0}건을 취소했습니다.",
        "Cancelled {0} waiting resets because the file or metadata changed.",
    ),
    ("취소됨 {0}장", "{0} cancelled"),
];

/// Localize the encoder's size-limit error while preserving the per-photo failure prefix.
pub(crate) fn export_failure(line: &str) -> String {
    if let Some((prefix, detail)) = line.rsplit_once("JPEG file-size limit (") {
        if let Some((kb, quality)) =
            detail.strip_suffix(" or higher").and_then(|s| s.split_once(" KB) cannot be met at quality "))
        {
            if kb.parse::<u32>().is_ok() && quality.parse::<u32>().is_ok() {
                return format!(
                    "{prefix}{}",
                    tr_with("품질 {1} 이상에서는 JPEG 파일 크기 제한({0} KB)을 맞출 수 없습니다.", &[kb, quality])
                );
            }
        }
    }
    line.to_owned()
}

pub(crate) fn preset_error(message: String) -> String {
    match message.as_str() {
        "preset name conflicts with another preset name or ID" => {
            tr("다른 프리셋의 이름이나 ID와 겹치지 않는 이름을 입력해 주세요.")
        }
        "preset name must not be empty" => tr("프리셋 이름을 입력해 주세요."),
        "preset name must be at most 80 characters" => tr("프리셋 이름은 80자 이내로 입력해 주세요."),
        "preset name must not contain control characters" => tr("프리셋 이름에 제어 문자를 사용할 수 없습니다."),
        _ => message,
    }
}

/// Returns `true` if `text` contains any Korean Hangul syllable or Jamo character.
pub fn contains_hangul(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\u{AC00}'..='\u{D7A3}' | '\u{3131}'..='\u{318E}' | '\u{1100}'..='\u{11FF}'))
}

/// The translation of `source` for the current language: the app's table first, then the oracle's.
pub fn tr(source: &str) -> String {
    if grainy_i18n::language() == Language::English {
        if let Some((_, english)) = ENGLISH.iter().find(|(k, _)| *k == source) {
            return (*english).to_owned();
        }
    }
    grainy_i18n::tr(source)
}

/// [`tr`], then `{0}`, `{1}`… filled with `values` (Python's `str.format`).
pub fn tr_with(source: &str, values: &[&str]) -> String {
    let text = tr(source);
    grainy_i18n::format(&text, values).unwrap_or(text)
}

/// Translates dynamic user-visible strings (history rows, monitor status lines, lens descriptions,
/// and lower-crate error messages) in English mode while leaving Korean mode untouched.
pub fn tr_dynamic(text: &str) -> String {
    if grainy_i18n::language() != Language::English || !contains_hangul(text) {
        return text.to_owned();
    }
    let exact = tr(text);
    if !contains_hangul(&exact) {
        return exact;
    }
    if text.contains('\n') {
        return text.split('\n').map(tr_dynamic_line).collect::<Vec<_>>().join("\n");
    }
    tr_dynamic_line(text)
}

fn tr_dynamic_line(line: &str) -> String {
    if !contains_hangul(line) {
        return line.to_owned();
    }
    let exact = tr(line);
    if !contains_hangul(&exact) {
        return exact;
    }
    for (marker, template) in
        [(" (복구 실패: ", "{0} (복구 실패: {1})"), (" (원래 폴더 복구 실패: ", "{0} (원래 폴더 복구 실패: {1})")]
    {
        if let Some((reason, cause)) = line.strip_suffix(')').and_then(|s| s.rsplit_once(marker)) {
            return tr_with(template, &[&tr_dynamic_line(reason), &tr_dynamic_line(cause)]);
        }
    }
    if let Some(rest) = line.strip_suffix(" 이전") {
        return format!("Before {}", tr_dynamic_line(rest));
    }
    if let Some(rest) = line.strip_prefix("Lightroom 상태 · ") {
        return format!("Lightroom state · {}", tr_dynamic_line(rest));
    }
    if let Some(rest) = line.strip_prefix("AI 작업 전 · ") {
        return format!("Before AI edit · {}", tr_dynamic_line(rest));
    }
    if let Some(inner) = line.strip_prefix("먼지 ").and_then(|s| s.strip_suffix("개 제거")) {
        return format!("Remove {inner} dust spot(s)");
    }
    if let Some(screen) = line.strip_prefix("모니터: ") {
        return format!("Monitor: {}", tr_dynamic_line(screen));
    }
    if let Some(profile) = line.strip_prefix("적용 프로파일: ") {
        return format!("Active profile: {}", tr_dynamic_line(profile));
    }
    if let Some(os) = line.strip_suffix("가 현재 모니터에 제공한 프로파일입니다.") {
        return format!("Profile provided by {os} for the current monitor.");
    }
    if let Some(os) = line.strip_suffix(" 기본 색상(sRGB)을 사용합니다.") {
        return format!("Using {os} default colour (sRGB).");
    }
    if let Some(path) = line.strip_prefix("원본이 없습니다: ") {
        return format!("Original file missing: {path}");
    }
    if let Some(path) = line.strip_prefix("대상 파일이 이미 있습니다: ") {
        return format!("Destination file already exists: {path}");
    }
    if let Some(err) = line.strip_prefix("휴지통으로 옮기지 못했습니다: ") {
        return format!("Could not move to Trash: {}", tr_dynamic_line(err));
    }
    if let Some(err) = line.strip_prefix("프로파일을 읽을 수 없습니다. ") {
        return format!("Could not read profile. {}", tr_dynamic_line(err));
    }
    if let Some(err) = line.strip_prefix("검토를 불러오지 못했습니다: ") {
        return format!("Could not load review: {}", tr_dynamic_line(err));
    }
    if let Some(table) = line.strip_prefix("이 Lightroom 카탈로그 구조는 지원하지 않습니다: ") {
        return format!("This Lightroom catalog structure is not supported: {table}");
    }
    if let Some(err) = line.strip_prefix("오류: ") {
        return format!("Error: {}", tr_dynamic_line(err));
    }
    if let Some(reason) = line.strip_prefix("대상 렌즈가 달라 프로파일을 적용하지 않았습니다. ") {
        return format!("Skipped lens profile because the target lens differs. {}", tr_dynamic_line(reason));
    }
    if let Some(name) = line.strip_prefix("RAW 기본값: ") {
        return format!("RAW defaults: {}", tr_dynamic_line(name));
    }
    if let Some(iso) = line.strip_prefix("ISO ").and_then(|s| s.strip_suffix(" 디테일·검정 보정")) {
        return format!("ISO {iso} detail & blacks");
    }
    if let Some((prefix, crop)) = line.split_once(" · 센서 배율 ") {
        return format!("{prefix} · Crop factor {crop}");
    }
    if let Some(rest) = line.strip_prefix("처리하지 못했습니다: ") {
        return format!("Could not process: {}", tr_dynamic_line(rest));
    }
    if let Some(rest) = line.strip_prefix("Could not process: ") {
        return format!("Could not process: {}", tr_dynamic_line(rest));
    }
    if line.contains(" · ") {
        let translated: Vec<String> = line.split(" · ").map(tr_dynamic_line).collect();
        let joined = translated.join(" · ");
        if joined != line {
            return joined;
        }
    }
    exact
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_entry_formats_in_both_languages() {
        for (ko, en) in ENGLISH {
            let n = ko.matches('{').count();
            assert_eq!(n, en.matches('{').count(), "{ko}");
            let values: Vec<String> = (0..n).map(|i| i.to_string()).collect();
            let refs: Vec<&str> = values.iter().map(String::as_str).collect();
            assert!(grainy_i18n::format(ko, &refs).is_ok() && grainy_i18n::format(en, &refs).is_ok(), "{ko}");
        }
    }

    #[test]
    fn no_duplicate_keys_and_no_hangul_in_english_values() {
        let mut seen = HashSet::new();
        let oracle = grainy_i18n::english_table();
        for (ko, en) in ENGLISH {
            assert!(seen.insert(*ko), "duplicate key in text::ENGLISH: {ko}");
            assert!(!contains_hangul(en), "English translation contains Hangul: {ko} -> {en}");
            if !matches!(*ko, "그림자" | "사진") {
                assert!(!oracle.contains_key(*ko), "text::ENGLISH should not shadow grainy-i18n key: {ko}");
            }
        }
    }

    #[test]
    fn tr_dynamic_translates_history_and_display_in_english() {
        let prev = grainy_i18n::language();
        grainy_i18n::set_language(Language::English);
        for (source, english) in [
            ("크리에이티브 프로파일", "Creative profiles"),
            ("이 단계에서 스냅샷 만들기", "Create snapshot from this step"),
            ("DNG 내장 게인 맵", "Embedded DNG gain map"),
            ("프리셋 강도", "Preset amount"),
            ("그림자 색조", "Shadows Tint"),
            ("원본 파일을 확인한 뒤 초기화합니다.", "This photo will be reset after its original file is checked."),
            (
                "원본 파일이 응답하지 않아 초기화하지 못했습니다.",
                "Could not reset because the original file did not respond.",
            ),
            (
                "원본 파일이 없어 RAW 기본 보정으로 초기화할 수 없습니다.",
                "Cannot reset to RAW defaults because the original file is missing.",
            ),
            (
                "원본 파일을 읽을 수 없어 RAW 기본 보정으로 초기화할 수 없습니다.",
                "Cannot reset to RAW defaults because the original file cannot be read.",
            ),
        ] {
            assert_eq!(tr(source), english);
        }
        for sample in [
            "렌즈 프로파일 파일이 지원 크기(16MB)를 넘었습니다.",
            "사진 경로가 비어 있습니다. (복구 실패: 소스 폴더가 디렉터리가 아닙니다.)",
            "일치하는 렌즈 프로파일이 없습니다.",
            "보정 변경 이전",
            "Lightroom 상태 · 이름 없는 상태",
            "먼지 4개 제거 이전",
            "모니터: 기본 화면\n적용 프로파일: sRGB\nWindows 기본 색상(sRGB)을 사용합니다.",
            "50mm · f/2.8 · 센서 배율 1.0",
            "왜곡 · 색수차 · 주변광량",
            "카메라를 선택해 주세요.",
        ] {
            let out = tr_dynamic(sample);
            assert!(!contains_hangul(&out), "still contains Hangul: {sample} -> {out}");
        }
        let failure = "photo.jpg: JPEG file-size limit (12 KB) cannot be met at quality 10 or higher";
        assert_eq!(export_failure(failure), failure);
        grainy_i18n::set_language(Language::Korean);
        assert_eq!(
            export_failure(failure),
            "photo.jpg: 품질 10 이상에서는 JPEG 파일 크기 제한(12 KB)을 맞출 수 없습니다."
        );
        grainy_i18n::set_language(prev);
    }
}
