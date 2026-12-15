//! Windows 上把 DropKit 图标嵌入 stub exe 资源；其他平台什么都不做。
//! winres 是 MIT 许可，与本项目 MIT 兼容。

fn main() {
    println!("cargo:rerun-if-changed=../../assets/dropkit.ico");
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("../../assets/dropkit.ico");
        res.set("FileDescription", "DropKit installer");
        res.set("ProductName", "DropKit");
        if let Err(e) = res.compile() {
            panic!("failed to embed Windows icon resource: {e}");
        }
    }
}
