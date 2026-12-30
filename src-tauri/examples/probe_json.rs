// 诊断：打印前端实际收到的 JSON
fn main() {
    let st = mini_tc_lib::asr::model_status();
    println!("{}", serde_json::to_string(&st).unwrap());
    println!("--- 字段名检查 ---");
    let v = serde_json::to_value(&st).unwrap();
    println!("keys = {:?}", v.as_object().unwrap().keys().collect::<Vec<_>>());
    println!("installed = {:?}", v.get("installed"));
    println!("installedViaCamel = {:?}", v.get("installed"));
}
