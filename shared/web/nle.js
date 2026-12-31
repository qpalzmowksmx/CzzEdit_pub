/* Both interchange formats use the same frame decisions. Local paths are
 * included only in the two XML files, never in the shared export bundle. */
(function(root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.CzzNLE = api;
})(globalThis, function() {
  'use strict';

  const rates = ['23.976', '24', '25', '29.97', '30', '50', '59.94', '60'];
  const sampleRates = [32000, 44100, 48000, 88200, 96000, 176400, 192000];
  function rateFor(fps) {
    if (!rates.includes(String(fps))) throw new Error('원본의 프레임 레이트를 선택해 주세요.');
    const base = Math.round(Number(fps));
    const ntsc = base !== Number(fps);
    return {base, ntsc, num: ntsc ? base * 1000 : base, den: ntsc ? 1001 : 1};
  }

  function fromProbe(probe) {
    const streams = probe.streams || [];
    const video = streams.filter(s => s.codec_type === 'video' && !s.disposition?.attached_pic);
    const audio = streams.filter(s => s.codec_type === 'audio');
    if (video.length !== 1 || audio.length > 1 || (audio.length && ![1, 2].includes(audio[0].channels))) {
      throw new Error('영상 한 트랙과 모노 또는 스테레오 오디오 최대 한 트랙인 파일을 선택해 주세요.');
    }
    const v = video[0];
    if ((v.field_order && !['progressive', 'unknown'].includes(v.field_order))
        || (v.sample_aspect_ratio && !['1:1', 'N/A'].includes(v.sample_aspect_ratio))) {
      throw new Error('정사각형 픽셀의 프로그레시브 원본을 선택해 주세요.');
    }
    const ratio = text => {
      const [n, d] = String(text).split('/').map(Number);
      return n / d;
    };
    const fps = rates.find(name => {
      const {num, den} = rateFor(name);
      return Math.abs(num / den - ratio(v.r_frame_rate)) < 0.0001;
    });
    const avg = ratio(v.avg_frame_rate);
    if (!fps || !Number.isFinite(avg) || Math.abs(avg - ratio(v.r_frame_rate)) > 0.001) {
      throw new Error('프레임 레이트가 일정한 원본(CFR)이 필요합니다. 원본의 FPS를 확인해 주세요.');
    }
    const durationMs = Math.round(Number(v.duration ?? probe.format?.duration) * 1000);
    if (!Number.isSafeInteger(durationMs) || durationMs <= 0) throw new Error('영상 길이를 확인할 수 없습니다. 원본 정보를 직접 입력해 주세요.');
    const channels = audio[0]?.channels ?? 0;
    const sampleRate = channels ? Number(audio[0].sample_rate) : 48000;
    if (!sampleRates.includes(sampleRate)) throw new Error('오디오 샘플 레이트를 확인해 주세요.');
    const timecode = v.tags?.timecode || streams.find(s => s.codec_type === 'data' && s.tags?.timecode)?.tags.timecode
      || probe.format?.tags?.timecode || '00:00:00:00';
    return {fps, width: v.width, height: v.height, channels, sampleRate, durationMs, timecode};
  }

  function sourceTimecode(value, rate) {
    const match = /^(\d{2}):([0-5]\d):([0-5]\d)([:;])(\d{2})$/.exec(value);
    const invalid = () => { throw new Error('원본 시작 타임코드(HH:MM:SS:FF 또는 DF의 HH:MM:SS;FF)를 확인해 주세요.'); };
    if (!match || +match[1] > 23 || +match[5] >= rate.base) invalid();
    const minutes = +match[1] * 60 + +match[2];
    const drop = match[4] === ';';
    let frames = (minutes * 60 + +match[3]) * rate.base + +match[5];
    if (drop) {
      const skip = rate.base === 60 ? 4 : 2;
      if (!rate.ntsc || rate.base === 24 || (minutes % 10 && +match[3] === 0 && +match[5] < skip)) invalid();
      frames -= skip * (minutes - Math.floor(minutes / 10));
    }
    return {frames, display: drop ? 'DF' : 'NDF', value};
  }

  function frames(ms, rate) {
    if (!Number.isSafeInteger(ms * rate.num) || ms < 0) throw new Error('원본 파일의 시간 범위를 확인해 주세요.');
    return Math.round(ms * rate.num / (1000 * rate.den));
  }

  function sourceFor(source, id) {
    const path = source?.path || '';
    const windows = /^[A-Za-z]:[\\/]/.test(path);
    const parts = (windows ? path.slice(2).replaceAll('\\', '/') : path).split('/');
    if (parts.shift() !== '' || !parts.length || /[\x00-\x1f\x7f]/.test(path)
        || parts.some(s => !s || s === '.' || s === '..')) {
      throw new Error('원본 파일의 전체 경로를 입력해 주세요. 예: /Volumes/Media/방송.mp4 또는 D:\\Media\\방송.mp4');
    }
    const {fps, width, height, sampleRate, channels, durationMs, offsetMs, timecode} = source;
    if (![width, height].every(n => Number.isInteger(n) && n > 0 && n <= 16384)
        || ![0, 1, 2].includes(channels) || (channels && !sampleRates.includes(sampleRate))) {
      throw new Error('원본 해상도와 오디오 설정을 확인해 주세요.');
    }
    if (!Number.isSafeInteger(durationMs) || durationMs <= 0 || !Number.isSafeInteger(offsetMs)) {
      throw new Error('원본 길이와 시차를 확인해 주세요.');
    }
    const rate = rateFor(fps);
    const url = (windows ? `/${path.slice(0, 2)}/` : '/') + parts.map(encodeURIComponent).join('/');
    return {id, url, name: parts.at(-1), rate, width, height, sampleRate, channels,
      tc: sourceTimecode(timecode, rate), durationMs, offsetMs, length: frames(durationMs, rate)};
  }

  function plan(rows, media) {
    if (!rows.length) throw new Error('내보낼 채택 컷이 없습니다.');
    const sources = new Map(), groups = new Map();
    for (const row of rows) {
      const {vod_sid: sid, group, order, in_ms, out_ms} = row;
      if (!sid || !row.video_id || row.video_id === 'demo' || row.review !== 'accepted' || row.body?.viewed !== true
          || row.release === 'blocked' || !group?.trim() || !Number.isInteger(order) || order < 1 || order > 9999
          || !Number.isSafeInteger(in_ms) || !Number.isSafeInteger(out_ms) || in_ms < 0
          || !Number.isSafeInteger(row.source_duration_ms) || out_ms <= in_ms || out_ms > row.source_duration_ms) {
        throw new Error(`${group || '묶음 미정'} #${order}: 원본·재생 확인·채택 상태와 IN/OUT을 확인해 주세요.`);
      }
      if (!sources.has(sid)) {
        try { sources.set(sid, sourceFor(media.get(sid), sources.size + 1)); }
        catch (error) { throw new Error(`VOD ${row.video_id}: ${error.message}`); }
      }
      const source = sources.get(sid);
      if (!groups.has(group)) groups.set(group, {name: group, source, cuts: [], length: 0});
      const sequence = groups.get(group);
      if (sequence.source.rate.num !== source.rate.num || sequence.source.rate.den !== source.rate.den) {
        throw new Error(`"${group}" 묶음의 원본 FPS가 다릅니다. 같은 FPS의 파일로 맞춰 주세요.`);
      }
      const a = in_ms + source.offsetMs, b = out_ms + source.offsetMs;
      if (a < 0 || b > source.durationMs) throw new Error(`${group} #${order}: 시차 적용 후 컷이 파일 범위를 벗어납니다.`);
      // Quantize the two absolute boundaries once. Adjacent cuts share their boundary.
      const start = frames(a, source.rate), end = frames(b, source.rate);
      if (end <= start) throw new Error(`${group} #${order}: 컷 길이가 한 프레임보다 짧습니다.`);
      const name = `${group} #${order} ${row.body.role || ''}`.trim();
      sequence.cuts.push({name, note: row.body.share_note || '', order, source, start, end, duration: end - start});
    }
    for (const seq of groups.values()) {
      seq.cuts.sort((a, b) => a.order - b.order);
      seq.source = seq.cuts[0].source;
      let previous = 0;
      for (const cut of seq.cuts) {
        if (cut.order === previous) throw new Error(`"${seq.name}" 묶음에 ${cut.order}번 컷이 두 개 있습니다.`);
        previous = cut.order;
        cut.offset = seq.length;
        seq.length += cut.duration;
      }
    }
    return {sources: [...sources.values()], sequences: [...groups.values()]};
  }

  function xml(s) {
    return String(s).replace(/[\x00-\x1f\uD800-\uDFFF\uFFFE\uFFFF]/gu, ' ')
      .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;').replace(/'/g, '&apos;');
  }
  const header = '<?xml version="1.0" encoding="UTF-8"?>\n';
  const seconds = (n, rate) => n === 0 ? '0s' : `${n * rate.den}/${rate.num}s`;

  function finalCut({sources, sequences}) {
    const out = [header + '<!DOCTYPE fcpxml>', '<fcpxml version="1.10">', '<resources>'];
    for (const s of sources) {
      const audio = s.channels ? ` hasAudio="1" audioSources="1" audioChannels="${s.channels}" audioRate="${s.sampleRate}"` : '';
      out.push(`<format id="f${s.id}" frameDuration="${seconds(1, s.rate)}" width="${s.width}" height="${s.height}" fieldOrder="progressive"/>`,
        `<asset id="a${s.id}" name="${xml(s.name)}" format="f${s.id}" hasVideo="1"${audio} start="${seconds(s.tc.frames, s.rate)}" duration="${seconds(s.length, s.rate)}">`,
        `<media-rep kind="original-media" src="file://${xml(s.url)}"/>`, '</asset>');
    }
    out.push('</resources>', '<event name="CzzEdit">');
    for (const seq of sequences) {
      const {id, rate} = seq.source;
      out.push(`<project name="${xml(seq.name)}">`,
        `<sequence format="f${id}" duration="${seconds(seq.length, rate)}" tcStart="0s" tcFormat="NDF" audioLayout="stereo" audioRate="48k">`, '<spine>');
      for (const cut of seq.cuts) {
        const s = cut.source, start = seconds(s.tc.frames + cut.start, rate);
        out.push(`<asset-clip ref="a${s.id}" name="${xml(cut.name)}" offset="${seconds(cut.offset, rate)}" start="${start}" duration="${seconds(cut.duration, rate)}" tcFormat="${s.tc.display}">`,
          `<marker start="${start}" duration="${seconds(1, rate)}" value="${xml(cut.name)}" note="${xml(cut.note)}"/>`,
          '</asset-clip>');
      }
      out.push('</spine>', '</sequence>', '</project>');
    }
    return out.concat('</event>', '</fcpxml>', '').join('\n');
  }

  function xRate(rate) {
    return `<rate><timebase>${rate.base}</timebase><ntsc>${rate.ntsc ? 'TRUE' : 'FALSE'}</ntsc></rate>`;
  }
  function xTimecode(rate, tc) {
    return `<timecode>${xRate(rate)}<string>${tc.value}</string><frame>${tc.frames}</frame><displayformat>${tc.display}</displayformat></timecode>`;
  }
  function xVideo(s) {
    return `<samplecharacteristics>${xRate(s.rate)}<width>${s.width}</width><height>${s.height}</height><anamorphic>FALSE</anamorphic><pixelaspectratio>square</pixelaspectratio><fielddominance>none</fielddominance></samplecharacteristics>`;
  }
  function xAudio(sampleRate) {
    return `<samplecharacteristics><depth>16</depth><samplerate>${sampleRate}</samplerate></samplecharacteristics>`;
  }
  function xFile(s) {
    const audio = s.channels ? `<audio>${xAudio(s.sampleRate)}<layout>${s.channels === 1 ? 'mono' : 'stereo'}</layout><channelcount>${s.channels}</channelcount></audio>` : '';
    return `<file id="file-${s.id}"><name>${xml(s.name)}</name><pathurl>file://localhost${xml(s.url)}</pathurl>`
      + `${xRate(s.rate)}<duration>${s.length}</duration>${xTimecode(s.rate, s.tc)}`
      + `<media><video>${xVideo(s)}</video>${audio}</media></file>`;
  }

  function premiere({sequences}) {
    const out = [header + '<!DOCTYPE xmeml>', '<xmeml version="5">', '<project><name>CzzEdit</name><children>'];
    const files = new Set();
    for (const [index, seq] of sequences.entries()) {
      const {rate} = seq.source;
      out.push(`<sequence id="sequence-${index + 1}"><name>${xml(seq.name)}</name><duration>${seq.length}</duration>${xRate(rate)}`,
        xTimecode(rate, {frames: 0, value: '00:00:00:00', display: 'NDF'}),
        `<media><video><format>${xVideo(seq.source)}</format>`);
      const tracks = [[], [], []];
      for (const [i, cut] of seq.cuts.entries()) {
        const s = cut.source;
        const links = [];
        for (let channel = 0; channel <= s.channels; channel++) {
          const id = `clip-${index + 1}-${i + 1}-${channel}`;
          const ref = `<mediatype>${channel ? 'audio' : 'video'}</mediatype><trackindex>${channel || 1}</trackindex>`;
          links.push({id, ref, position: tracks[channel].length + 1, stereo: channel && s.channels === 2});
        }
        const linked = links.map(l => `<link><linkclipref>${l.id}</linkclipref>${l.ref}<clipindex>${l.position}</clipindex>${l.stereo ? '<groupindex>1</groupindex>' : ''}</link>`).join('');
        for (const [channel, link] of links.entries()) {
          const file = files.has(s.id) ? `<file id="file-${s.id}"/>` : xFile(s);
          files.add(s.id);
          tracks[channel].push(`<clipitem id="${link.id}"><name>${xml(cut.name)}</name><duration>${s.length}</duration>${xRate(rate)}`
            + `<start>${cut.offset}</start><end>${cut.offset + cut.duration}</end><in>${cut.start}</in><out>${cut.end}</out>`
            + `${file}<sourcetrack>${link.ref}</sourcetrack>${linked}</clipitem>`);
        }
      }
      out.push('<track>', ...tracks[0], '</track></video>', `<audio><format>${xAudio(48000)}</format>`,
        '<outputs><group><index>1</index><numchannels>2</numchannels><channel><index>1</index></channel><channel><index>2</index></channel></group></outputs>');
      for (const track of tracks.slice(1)) if (track.length) out.push('<track>', ...track, '</track>');
      out.push('</audio></media>');
      for (const cut of seq.cuts) {
        out.push(`<marker><name>${xml(cut.name)}</name><comment>${xml(cut.note)}</comment><in>${cut.offset}</in><out>-1</out></marker>`);
      }
      out.push('</sequence>');
    }
    return out.concat('</children></project>', '</xmeml>', '').join('\n');
  }

  function build(rows, media) {
    const timeline = plan(rows, media);
    return {premiere: premiere(timeline), finalCut: finalCut(timeline), sequences: timeline.sequences};
  }
  return {build, rates, sampleRates, fromProbe};
});
