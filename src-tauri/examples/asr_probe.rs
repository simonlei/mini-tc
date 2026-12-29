// 端到端探针：对一个媒体文件跑完整的「抽音轨 → VAD → 识别 → 写 SRT」流程，
// 把进度与结果打到标准输出。
//
// 用途：出了「某个视频识别不出字幕」的问题时，先用这个探针把后端链路单独
// 跑一遍 —— 它绕开了前端、预览、设置面板，能快速区分是后端的问题还是
// 前端接线的问题。
//
// 用法：
//   cargo run --release --example asr_probe -- <媒体文件路径>
//
// 前置条件：
//   ① 模型已下载到 ~/.minitc/models/（在应用里打开「配置 → 插件设置」，
//      启用语音识别即可触发下载）；
//   ② 首次构建需要 sherpa-onnx 的预编译静态库。国内网络若下载失败，可用
//      SHERPA_ONNX_ARCHIVE_DIR 指向本地存放的归档目录。
//
// 退出码：0 成功，1 失败（失败原因打到 stdout）。

use std::sync::atomic::AtomicBool;

fn main() {
    let path = match std::env::args().nth(1) {
        Some(p) => p,
        None => {
            eprintln!("用法: cargo run --release --example asr_probe -- <媒体文件路径>");
            std::process::exit(2);
        }
    };

    let cancel = AtomicBool::new(false);
    let started = std::time::Instant::now();

    match mini_tc_lib::asr::generate_subtitle(&path, &cancel, |seconds, duration, stage| {
        println!("  [{stage}] 进度 {seconds:.1}s / {duration:.1}s");
    }) {
        Ok(srt) => {
            println!("OK 字幕文件: {srt}");
            println!("耗时 {:.2}s", started.elapsed().as_secs_f64());
            if let Ok(body) = std::fs::read_to_string(&srt) {
                println!("--- 字幕内容 ---");
                println!("{body}");
            }
        }
        Err(e) => {
            println!("ERR {e}");
            std::process::exit(1);
        }
    }
}
