mod backup;
mod config;
mod datasets;
mod http;
mod sparql;

use crate::backup::Tasks;
use crate::config::Config;
use crate::datasets::Datasets;
use oxhttp::Server;
use std::error::Error;
use std::net::ToSocketAddrs;
use std::sync::Arc;
use std::thread;
use std::thread::available_parallelism;
use std::time::Duration;

pub struct App {
    config: Config,
    datasets: Datasets,
    tasks: Tasks,
}

fn main() -> Result<(), Box<dyn Error>> {
    let config = Config::from_env()?;
    let datasets = Datasets::new(&config)?;
    let app = Arc::new(App {
        tasks: Tasks::default(),
        datasets,
        config,
    });

    let maintenance = Arc::clone(&app);
    thread::Builder::new()
        .name("maintenance".into())
        .spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(10));
                maintenance.datasets.maintenance();
            }
        })?;

    let handler = Arc::clone(&app);
    let mut server = Server::new(move |request| http::handle(&handler, request))
        .with_global_timeout(Duration::from_secs(app.config.http_timeout))
        .with_server_name(concat!("oxigraph-docker/", env!("CARGO_PKG_VERSION")))?
        .with_max_concurrent_connections(available_parallelism()?.get() * 128);
    for socket in app.config.bind.to_socket_addrs()? {
        server = server.bind(socket);
    }
    let server = server.spawn()?;
    eprintln!(
        "Listening on http://{} (data in {})",
        app.config.bind,
        app.config.base.display()
    );
    server.join()?;
    Ok(())
}
