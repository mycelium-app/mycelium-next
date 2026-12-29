use std::{
    io::{self, IsTerminal, Write},
    path::Path,
};

use anyhow::{Context, Result, bail};
use runtime_protocol::{
    client::Client,
    command::{Command, Reply},
};
use tokio::io::{AsyncBufReadExt, BufReader};

/// Joins the running server to the network of the code that is typed first,
/// after the person who typed it has compared the pictures.
pub async fn join(socket: &Path) -> Result<()> {
    let (client, _messages) = Client::connect(socket).await?;
    let mut typed = BufReader::new(tokio::io::stdin()).lines();
    if io::stdin().is_terminal() {
        print!("Join code: ");
        io::stdout().flush()?;
    }

    let code = typed.next_line().await.context("Could not read the code")?;
    let code = code.context("Enter the code that the other machine shows")?;
    let name = rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned();
    let find = Command::JoinNetwork {
        code: code.trim().to_owned(),
        name: Some(name),
    };
    let Reply::Joining { pictures, .. } = client.request(find).await? else {
        bail!("Mycelium Runtime gave another answer than expected. Restart it");
    };

    println!("The other machine has to show the same pictures in the same order:");
    for picture in pictures {
        println!("  {}", picture.name);
    }

    print!("Type yes if they are the same: ");
    io::stdout().flush()?;
    let answer = typed
        .next_line()
        .await
        .context("Could not read the answer")?;
    if answer.is_none_or(|answer| answer.trim() != "yes") {
        bail!("Not joined");
    }

    println!("Confirm on the other machine too.");
    client.request(Command::ConfirmNetwork).await?;
    println!("Joined.");
    Ok(())
}
