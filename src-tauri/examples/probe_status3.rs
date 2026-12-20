// 诊断：验证状态查询在加了校验缓存后的耗时
fn main() {
    for i in 0..4 {
        let t = std::time::Instant::now();
        let st = mini_tc_lib::asr::model_status();
        let el = t.elapsed().as_secs_f64();
        println!(
            "call#{} elapsed={:.4}s supported={} installed={}",
            i + 1, el, st.supported, st.installed
        );
    }
    println!("--- asr_supported（平台判定，不该碰模型）---");
    for i in 0..3 {
        let t = std::time::Instant::now();
        let s = mini_tc_lib::asr::supported();
        println!("call#{} elapsed={:.4}s supported={}", i + 1, t.elapsed().as_secs_f64(), s);
    }
}
