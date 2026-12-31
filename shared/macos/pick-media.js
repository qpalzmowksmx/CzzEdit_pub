// Run with /usr/bin/osascript -l JavaScript. Only inspect a user-selected file.
ObjC.import('Foundation');

function inspectMovie(path) {
  const binaries = ['/opt/homebrew/bin/ffprobe', '/usr/local/bin/ffprobe', '/opt/local/bin/ffprobe'];
  const binary = binaries.find(p => $.NSFileManager.defaultManager.isExecutableFileAtPath(p));
  if (!binary) return {path, reason: 'ffprobe를 찾지 못했습니다. 원본 정보를 직접 확인해 주세요.'};
  const task = $.NSTask.alloc.init;
  task.launchPath = binary;
  task.arguments = ['-v', 'error', '-protocol_whitelist', 'file', '-format_whitelist', 'mov,matroska,webm,mpegts',
    '-show_entries', 'stream=codec_type,width,height,field_order,sample_aspect_ratio,r_frame_rate,avg_frame_rate,duration,sample_rate,channels:stream_disposition=attached_pic:stream_tags=timecode:format=duration:format_tags=timecode',
    '-of', 'json', path];
  const output = $.NSPipe.pipe;
  task.standardOutput = output;
  task.standardError = $.NSFileHandle.fileHandleWithNullDevice;
  task.launch;
  const data = output.fileHandleForReading.readDataToEndOfFile;
  task.waitUntilExit;
  if (task.terminationStatus !== 0) return {path, reason: '영상 정보를 읽지 못했습니다. 원본 정보를 직접 확인해 주세요.'};
  return {path, probe: JSON.parse(ObjC.unwrap($.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding)))};
}

function run() {
  const app = Application.currentApplication();
  app.includeStandardAdditions = true;
  try {
    const chosen = app.chooseFile({withPrompt: 'CzzEdit · 이 VOD와 일치하는 로컬 영상 선택', ofType: ['public.movie']});
    return JSON.stringify(inspectMovie(chosen.toString()));
  } catch (error) {
    if (error.errorNumber === -128) return '{"cancelled":true}';
    throw error;
  }
}
