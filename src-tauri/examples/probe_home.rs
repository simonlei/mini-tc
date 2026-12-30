// 诊断：ASR 模块解析出的模型根目录 vs 项目其它模块的 home_dir()
fn main() {
    println!("HOME env      = {:?}", std::env::var("HOME").ok());
    println!("USERPROFILE   = {:?}", std::env::var("USERPROFILE").ok());
    println!("asr models_root = {}", mini_tc_lib::asr::models_root().display());
    let st = mini_tc_lib::asr::model_status();
    println!("supported={} installed={}", st.supported, st.installed);
    println!("root={}", st.root);
    for f in &st.files {
        println!("  {} ready={} size={} path={}", f.name, f.ready, f.size, f.path);
    }
    println!("config dir probe: {}", mini_tc_lib::debug_home_dir());
}
