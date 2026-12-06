//! Ties the pieces together: credentials → provider → selection → output.

use std::io::Write;

use crate::albums::{self, Album};
use crate::catalog::Service;
use crate::cli::{Cli, Format};
use crate::credentials::{Credentials, Sources};
use crate::error::{Error, Result};
use crate::http::{Client, RetryPolicy};
use crate::link::Link;
use crate::output::{self, AlbumReport, Report};
use crate::progress::Progress;
use crate::providers::{Endpoints, Query, spotify, tidal};

/// Everything a run needs from its environment.
#[derive(Clone, Debug)]
pub struct Config {
    pub credentials: Sources,
    pub spotify: Endpoints,
    pub tidal: Endpoints,
    pub retry: RetryPolicy,
}

impl Config {
    /// The real services, with credentials from the standard places.
    pub fn standard() -> Result<Self> {
        Ok(Self {
            credentials: Sources::standard()?,
            spotify: Endpoints::spotify(),
            tidal: Endpoints::tidal(),
            retry: RetryPolicy::default(),
        })
    }
}

/// Looks up `cli.link` and writes the result on `out`: an artist's albums, or an
/// album's cover link. The summary and progress go to `err` and `progress`.
pub fn run(
    cli: &Cli,
    config: &Config,
    out: &mut dyn Write,
    err: &mut dyn Write,
    progress: &dyn Progress,
) -> Result<()> {
    let service = cli.link.service();
    let credentials = config.credentials.credentials(service)?;
    let progress = if cli.quiet { &() } else { progress };
    let client = Client::new(service, config.retry, progress);

    progress.start(service);
    let fetched = fetch(cli, config, &client, &credentials);
    progress.finish();

    match (fetched?, cli.output_format()) {
        (Fetched::Artist(report), Format::Text) => {
            if !cli.quiet {
                output::write_summary(err, &report)?;
                if !report.albums.is_empty() {
                    writeln!(err)?;
                }
                err.flush()?;
            }
            output::write_text(out, &report)?;
        }
        (Fetched::Artist(report), Format::Json) => output::write_json(out, &report)?,
        (Fetched::Album(report), Format::Text) => output::write_cover(out, &report)?,
        (Fetched::Album(report), Format::Json) => output::write_json(out, &report)?,
    }
    out.flush()?;
    Ok(())
}

/// What a link led to.
enum Fetched {
    Artist(Report),
    Album(AlbumReport),
}

fn fetch(
    cli: &Cli,
    config: &Config,
    client: &Client<'_>,
    credentials: &Credentials,
) -> Result<Fetched> {
    let country = &cli.country;
    match &cli.link {
        Link::Artist { service, id } => {
            let include = cli.include();
            let query = Query {
                artist_id: id,
                country,
                include,
            };
            let catalog = match service {
                Service::Spotify => {
                    spotify::fetch_catalog(client, &config.spotify, credentials, query)
                }
                Service::Tidal => tidal::fetch_catalog(client, &config.tidal, credentials, query),
            }?;
            Ok(Fetched::Artist(Report {
                service: *service,
                country: country.clone(),
                artist: catalog.artist,
                include,
                albums: albums::select(catalog.releases, include),
            }))
        }
        Link::TidalAlbum { id } => {
            let release = tidal::fetch_album(client, &config.tidal, credentials, id, country)?;
            let album = Album::from_release(release).ok_or_else(|| Error::NoCoverArt {
                service: Service::Tidal,
                id: id.clone(),
            })?;
            Ok(Fetched::Album(AlbumReport {
                service: Service::Tidal,
                country: country.clone(),
                album,
            }))
        }
    }
}
