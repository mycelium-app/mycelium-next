use std::{env, io, path::PathBuf, process};

use anyhow::{Result, bail};
use memory_server::{connect, script, server};
use runtime_client::app;
use runtime_protocol::client;

#[tokio::main]
async fn main() -> Result<()> {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    match arguments.as_slice() {
        [] => {}
        [argument] if argument == "connect" => process::exit(i32::from(connect::run().await)),
        _ => bail!("the only argument is connect"),
    }

    let (runtime, messages) = app::connect().await?;
    let write_script = || {
        let written = env::current_exe().and_then(|program| {
            let folder = env::var_os("MYCELIUM_APP_DATA_DIR").map(PathBuf::from);
            let folders = folder.zip(client::runtime_folder());
            let (folder, runtime_folder) = folders.ok_or(io::ErrorKind::NotFound)?;
            script::write(&folder, &program, &runtime_folder)
        });
        if let Err(error) = written {
            eprintln!("The program connect was not written: {error}");
        }
    };
    server::run(runtime, messages, write_script).await?;
    Ok(())
}
