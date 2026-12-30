// 音轨诊断探针：只看「能不能解出音轨」，不跑识别。
//
// 用途：视频识别不出字幕时，用它区分两种情况 ——
//   · 音轨都解不出来 → 问题在容器/编码（symphonia 读不了这个文件）；
//   · 音轨能解出来但没文本 → 问题在 VAD 或识别（音频里可能没人说话）。
//
// 用法：
//   cargo run --release --example probe_audio -- <媒体文件路径> [更多路径...]
//
// 输出示例：
//   C:/videos/a.mp4 => track#1 codec=CodecType(4100) rate=Some(44100) channels=Some(2);
//                      | 解码: 11.52s @44100Hz rms=0.03743 peak=0.89392
//
// `codec=4100` 是 AAC，`264` 是 PCM，`0`（NULL）说明该轨道的编码没识别出来。
// `rms` 接近 0 说明音轨基本是静音，`peak` 高而 `rms` 低说明是音乐或噪声。

fn main() {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    if paths.is_empty() {
        eprintln!("用法: cargo run --release --example probe_audio -- <媒体文件路径>");
        std::process::exit(2);
    }

    for path in paths {
        match mini_tc_lib::asr::debug_probe(&path) {
            Ok(info) => println!("{path} => {info}"),
            Err(e) => println!("{path} => ERR {e}"),
        }
    }
}
