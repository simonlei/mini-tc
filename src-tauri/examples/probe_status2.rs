// 诊断：模拟前端 asr_model_status 的返回内容 + 测量耗时
fn main() {
    for i in 0..3 {
        let t = std::time::Instant::now();
        let st = mini_tc_lib::asr::model_status();
        let el = t.elapsed().as_secs_f64();
        println!(
            "call#{} elapsed={:.3}s supported={} installed={} root={}",
            i + 1,
            el,
            st.supported,
            st.installed,
            st.root
        );
        for f in &st.files {
            println!("    {} ready={} corrupt={} size={}", f.name, f.ready, f.corrupt, f.size);
        }
    }
}
