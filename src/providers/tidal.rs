//! TIDAL API v2 (JSON:API).
//!
//! An artist link:
//!
//! ```text
//! POST https://auth.tidal.com/v1/oauth2/token
//! GET  /v2/artists/{id}?countryCode=…&include=albums.coverArt
//! GET  /v2/artists/{id}/relationships/albums?countryCode=…&include=albums.coverArt&page[cursor]=…
//!      (repeated while there is a `next` link)
//! ```
//!
//! An album link:
//!
//! ```text
//! POST https://auth.tidal.com/v1/oauth2/token
//! GET  /v2/albums/{id}?countryCode=…&include=coverArt
//! ```
//!
//! * Responses are JSON:API documents: related resources arrive in a shared
//!   `included` array and are joined by `type` and `id`.
//! * `include=albums.coverArt` returns the albums *and* their cover art in
//!   the same response. The artist request already carries the first page of
//!   albums, so most artists need a single API request.
//! * Pages hold 20 albums. There is no page-size parameter and no server-side
//!   album-type filter (`filter[albumType]` is rejected), so singles are paged
//!   through even when only albums are wanted.
//! * TIDAL allows a burst of about 10 requests, then answers HTTP 429 with
//!   `Retry-After` (4 s when observed). Keeping the request count low is the
//!   best defense; the HTTP client waits and retries.
//! * TIDAL has no "compilation" album type. Covers go up to 1280×1280 px; an
//!   artwork lists its files from the largest (1280×1280) down to 80×80.
//! * An unknown album ID, or one not in the country's catalog, is a 404.
//! * An album's `mediaTags` name its audio formats: `LOSSLESS` (16-bit/44.1 kHz),
//!   `HIRES_LOSSLESS` (24-bit, up to 192 kHz) and `DOLBY_ATMOS`. TIDAL often lists
//!   the same album several times, once per format, under different IDs. The exact
//!   sample rate and bit depth aren't in the catalog. The playback manifests
//!   (`/trackManifests`) show a preview's sample rate, but it was the same for a hi-res
//!   copy and a copy tagged `LOSSLESS` only, so it doesn't tell copies apart.

use std::collections::HashMap;

use serde::Deserialize;

use super::{Endpoints, MAX_PAGES, Query, artist_not_found, fetch_access_token};
use crate::catalog::{Artist, Catalog, Formats, Image, Release, ReleaseType, Service};
use crate::credentials::Credentials;
use crate::error::{Error, Result};
use crate::http::Client;

/// Albums plus their cover art. TIDAL includes the intermediate `albums` of a
/// nested include, so `albums,albums.coverArt` isn't needed.
const INCLUDE: &str = "include=albums.coverArt";

impl Endpoints {
    /// The real TIDAL endpoints.
    #[must_use]
    pub fn tidal() -> Self {
        Self {
            token_url: "https://auth.tidal.com/v1/oauth2/token".to_owned(),
            api_base: "https://openapi.tidal.com/v2".to_owned(),
        }
    }
}

/// Fetches the artist and their releases of the requested types.
pub fn fetch_catalog(
    client: &Client<'_>,
    endpoints: &Endpoints,
    credentials: &Credentials,
    query: Query<'_>,
) -> Result<Catalog> {
    let authorization = authorization(client, endpoints, credentials)?;
    let headers = headers(&authorization);

    // The artist document carries the first page of albums.
    let url = format!(
        "{}/artists/{}?countryCode={}&{INCLUDE}",
        endpoints.api_base, query.artist_id, query.country
    );
    let artist: ArtistDocument = client
        .get_json(&url, &headers, "fetching the artist")
        .map_err(|err| artist_not_found(err, query))?;
    let first_page = artist.data.relationships.albums;
    let mut releases = collect(&first_page.data, &artist.included, query);

    let mut next = next_page_url(endpoints, first_page.links);
    let mut pages = 1;
    while let Some(url) = next {
        if pages == MAX_PAGES {
            return Err(Error::UnexpectedResponse {
                service: Service::Tidal,
                context: "fetching albums",
                reason: format!("more than {MAX_PAGES} pages"),
            });
        }
        let page: RelationshipDocument = client.get_json(&url, &headers, "fetching albums")?;
        releases.extend(collect(&page.data, &page.included, query));
        next = next_page_url(endpoints, page.links);
        pages += 1;
    }

    Ok(Catalog {
        service: Service::Tidal,
        artist: Artist {
            id: query.artist_id.to_owned(),
            name: artist.data.attributes.name,
            url: share_link("artist", query.artist_id),
        },
        releases,
    })
}

/// Fetches one album and its cover art.
pub fn fetch_album(
    client: &Client<'_>,
    endpoints: &Endpoints,
    credentials: &Credentials,
    album_id: &str,
    country: &str,
) -> Result<Release> {
    let authorization = authorization(client, endpoints, credentials)?;
    let url = format!(
        "{}/albums/{album_id}?countryCode={country}&include=coverArt",
        endpoints.api_base
    );
    let album: AlbumDocument = client
        .get_json(&url, &headers(&authorization), "fetching the album")
        .map_err(|err| match err {
            Error::Status { status: 404, .. } => Error::AlbumNotFound {
                service: Service::Tidal,
                id: album_id.to_owned(),
                country: country.to_owned(),
            },
            other => other,
        })?;
    let AlbumResource {
        id,
        attributes,
        relationships,
    } = &album.data;
    Ok(release(
        id,
        attributes,
        relationships,
        &artworks(&album.included),
    ))
}

/// The `Authorization` header value for API requests.
fn authorization(
    client: &Client<'_>,
    endpoints: &Endpoints,
    credentials: &Credentials,
) -> Result<String> {
    let token = fetch_access_token(client, &endpoints.token_url, credentials)?;
    Ok(format!("Bearer {token}"))
}

fn headers(authorization: &str) -> [(&'static str, &str); 2] {
    [
        ("Authorization", authorization),
        ("Accept", "application/vnd.api+json"),
    ]
}

/// The releases `identifiers` refer to, looked up in `included`, of the requested types.
fn collect(identifiers: &[Identifier], included: &[Included], query: Query<'_>) -> Vec<Release> {
    let albums: HashMap<&str, (&AlbumAttributes, &AlbumRelationships)> = included
        .iter()
        .filter_map(|resource| match resource {
            Included::Albums {
                id,
                attributes,
                relationships,
            } => Some((id.as_str(), (attributes, relationships))),
            _ => None,
        })
        .collect();
    let artworks = artworks(included);

    identifiers
        .iter()
        .filter_map(|identifier| {
            let &(attributes, relationships) = albums.get(identifier.id.as_str())?;
            Some(release(
                &identifier.id,
                attributes,
                relationships,
                &artworks,
            ))
        })
        .filter(|release| query.include.contains(release.release_type))
        .collect()
}

/// The artworks in `included`, by ID.
fn artworks(included: &[Included]) -> HashMap<&str, &ArtworkAttributes> {
    included
        .iter()
        .filter_map(|resource| match resource {
            Included::Artworks { id, attributes } => Some((id.as_str(), attributes)),
            _ => None,
        })
        .collect()
}

/// An album as a release, with the cover images among `artworks`.
/// Animated covers (`VIDEO`) are skipped.
fn release(
    id: &str,
    attributes: &AlbumAttributes,
    relationships: &AlbumRelationships,
    artworks: &HashMap<&str, &ArtworkAttributes>,
) -> Release {
    let images = relationships
        .cover_art
        .data
        .iter()
        .filter_map(|artwork| artworks.get(artwork.id.as_str()))
        .filter(|artwork| {
            artwork
                .media_type
                .as_deref()
                .is_none_or(|kind| kind == "IMAGE")
        })
        .flat_map(|artwork| &artwork.files)
        .map(|file| Image {
            url: file.href.clone(),
            width: file.meta.as_ref().map(|size| size.width),
            height: file.meta.as_ref().map(|size| size.height),
        })
        .collect();
    Release {
        id: id.to_owned(),
        title: display_title(&attributes.title, attributes.version.as_deref()),
        release_date: attributes.release_date.clone().unwrap_or_default(),
        release_type: release_type(attributes.album_type.as_deref()),
        url: share_link("album", id),
        images,
        formats: formats(&attributes.media_tags),
        // An artist's albums relationship lists only their own releases.
        by_artist: true,
    }
}

/// The absolute URL of the next page, if any.
///
/// TIDAL's links are relative to the API root (`/artists/…`). The link in the
/// artist document lacks the `include` parameter, so it is added back.
fn next_page_url(endpoints: &Endpoints, links: Links) -> Option<String> {
    let link = links.next?;
    let url = if link.starts_with("http://") || link.starts_with("https://") {
        link
    } else {
        format!("{}{link}", endpoints.api_base)
    };
    Some(if url.contains("include=") {
        url
    } else {
        format!("{url}&{INCLUDE}")
    })
}

/// A link in the form the TIDAL apps share, e.g. `https://tidal.com/album/17014237/u`.
/// (The API's own `TIDAL_SHARING` links use the older `/browse/album/…` form.)
fn share_link(kind: &str, id: &str) -> String {
    format!("https://tidal.com/{kind}/{id}/u")
}

/// The title plus TIDAL's separate version attribute, as the TIDAL apps show it:
/// "OK Computer" + "OKNOTOK 1997 2017" → "OK Computer (OKNOTOK 1997 2017)".
fn display_title(title: &str, version: Option<&str>) -> String {
    match version.map(str::trim) {
        Some(version)
            if !version.is_empty() && !title.to_lowercase().contains(&version.to_lowercase()) =>
        {
            format!("{title} ({version})")
        }
        _ => title.to_owned(),
    }
}

/// The formats in an album's `mediaTags`, e.g. `["HIRES_LOSSLESS", "LOSSLESS"]`.
/// Other tags are ignored.
fn formats(media_tags: &[String]) -> Formats {
    let has = |tag: &str| media_tags.iter().any(|t| t.eq_ignore_ascii_case(tag));
    Formats {
        lossless: has("LOSSLESS"),
        hires: has("HIRES_LOSSLESS"),
        atmos: has("DOLBY_ATMOS"),
    }
}

fn release_type(album_type: Option<&str>) -> ReleaseType {
    match album_type {
        Some(kind) if kind.eq_ignore_ascii_case("EP") => ReleaseType::Ep,
        Some(kind) if kind.eq_ignore_ascii_case("SINGLE") => ReleaseType::Single,
        _ => ReleaseType::Album,
    }
}

// JSON:API shapes: only the fields we use. Unknown fields are ignored.

#[derive(Deserialize)]
struct ArtistDocument {
    data: ArtistResource,
    #[serde(default)]
    included: Vec<Included>,
}

#[derive(Deserialize)]
struct ArtistResource {
    attributes: ArtistAttributes,
    #[serde(default)]
    relationships: ArtistRelationships,
}

#[derive(Deserialize)]
struct ArtistAttributes {
    name: String,
}

#[derive(Deserialize, Default)]
struct ArtistRelationships {
    #[serde(default)]
    albums: Relationship,
}

/// A page of a to-many relationship.
#[derive(Deserialize, Default)]
struct Relationship {
    #[serde(default)]
    data: Vec<Identifier>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize)]
struct AlbumDocument {
    data: AlbumResource,
    #[serde(default)]
    included: Vec<Included>,
}

#[derive(Deserialize)]
struct AlbumResource {
    id: String,
    attributes: AlbumAttributes,
    #[serde(default)]
    relationships: AlbumRelationships,
}

#[derive(Deserialize)]
struct RelationshipDocument {
    #[serde(default)]
    data: Vec<Identifier>,
    #[serde(default)]
    included: Vec<Included>,
    #[serde(default)]
    links: Links,
}

#[derive(Deserialize, Default)]
struct Links {
    next: Option<String>,
}

#[derive(Deserialize)]
struct Identifier {
    id: String,
}

/// A resource from `included`, by its `type`.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Included {
    Albums {
        id: String,
        attributes: AlbumAttributes,
        #[serde(default)]
        relationships: AlbumRelationships,
    },
    Artworks {
        id: String,
        attributes: ArtworkAttributes,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlbumAttributes {
    title: String,
    album_type: Option<String>,
    release_date: Option<String>,
    version: Option<String>,
    #[serde(default)]
    media_tags: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AlbumRelationships {
    #[serde(default)]
    cover_art: Relationship,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtworkAttributes {
    media_type: Option<String>,
    #[serde(default)]
    files: Vec<ArtworkFile>,
}

#[derive(Deserialize)]
struct ArtworkFile {
    href: String,
    meta: Option<Size>,
}

#[derive(Deserialize)]
struct Size {
    width: u32,
    height: u32,
}

#[cfg(test)]
mod tests {
    use mockito::{Mock, ServerGuard};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::catalog::Include;
    use crate::http::{RetryObserver, RetryPolicy, Wait};

    const BEARER: &str = "Bearer test-tidal-token";
    const ACCEPT: &str = "application/vnd.api+json";
    /// The artist document's `next` link, with `include` added back.
    const PAGE_2: &str = "/v2/artists/4242/relationships/albums?countryCode=US&page%5Bcursor%5D=page2&include=albums.coverArt";

    fn fixture(name: &str) -> String {
        let path = format!("{}/tests/fixtures/tidal/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{path}: {err}"))
    }

    fn mock_token_and_artist(server: &mut ServerGuard, country: &str) -> Vec<Mock> {
        vec![
            server
                .mock("POST", "/v1/oauth2/token")
                .with_body(fixture("token.json"))
                .create(),
            server
                .mock(
                    "GET",
                    format!("/v2/artists/4242?countryCode={country}&include=albums.coverArt")
                        .as_str(),
                )
                .match_header("authorization", BEARER)
                .match_header("accept", ACCEPT)
                .with_body(fixture("artist.json"))
                .create(),
        ]
    }

    fn mock_page_2(server: &mut ServerGuard) -> Mock {
        server
            .mock("GET", PAGE_2)
            .match_header("authorization", BEARER)
            .match_header("accept", ACCEPT)
            .with_body(fixture("albums-page-2.json"))
            .create()
    }

    fn fetch(
        server: &ServerGuard,
        country: &str,
        include: Include,
        observer: &dyn RetryObserver,
    ) -> Result<Catalog> {
        let endpoints = Endpoints {
            token_url: format!("{}/v1/oauth2/token", server.url()),
            api_base: format!("{}/v2", server.url()),
        };
        let credentials = Credentials {
            client_id: "id".into(),
            client_secret: "secret".into(),
        };
        let retry = RetryPolicy {
            backoff: std::time::Duration::ZERO,
            ..RetryPolicy::default()
        };
        let client = Client::new(Service::Tidal, retry, observer);
        fetch_catalog(
            &client,
            &endpoints,
            &credentials,
            Query {
                artist_id: "4242",
                country,
                include,
            },
        )
    }

    #[test]
    fn reads_albums_and_covers_from_the_artist_document_and_later_pages() {
        let mut server = mockito::Server::new();
        let mut mocks = mock_token_and_artist(&mut server, "US");
        mocks.push(mock_page_2(&mut server));

        let catalog = fetch(&server, "US", Include::ALBUMS, &()).unwrap();

        mocks.iter().for_each(Mock::assert);
        assert_eq!(catalog.service, Service::Tidal);
        assert_eq!(catalog.artist.name, "The Test Pilots");
        assert_eq!(catalog.artist.url, "https://tidal.com/artist/4242/u");

        // Albums only, in TIDAL's order (the order of `data`, not of `included`).
        let titles: Vec<_> = catalog.releases.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "First Light",
                "Night Drive (Deluxe Edition)",
                "Live at the Roundhouse",
                "First Light", // the hi-res copy, listed separately
            ]
        );

        let first_light = &catalog.releases[0];
        assert_eq!(first_light.release_date, "2015-04-10");
        assert_eq!(first_light.release_type, ReleaseType::Album);
        assert_eq!(first_light.url, "https://tidal.com/album/1001/u");
        assert_eq!(first_light.images.len(), 2);
        assert_eq!(
            first_light.images[1].url,
            "https://resources.tidal.com/images/first/light/1280x1280.jpg"
        );
        assert_eq!(first_light.images[1].width, Some(1280));
        assert_eq!(
            first_light.formats,
            Formats {
                lossless: true,
                ..Formats::default()
            }
        );
        let hires_copy = &catalog.releases[3];
        assert_eq!(hires_copy.url, "https://tidal.com/album/1006/u");
        assert_eq!(
            hires_copy.formats,
            Formats {
                lossless: true,
                hires: true,
                atmos: false
            }
        );

        // The animated cover is skipped; only the still image remains.
        let roundhouse = &catalog.releases[2];
        assert_eq!(roundhouse.images.len(), 1);
        assert_eq!(
            roundhouse.images[0].url,
            "https://resources.tidal.com/images/roundhouse/1280x1280.jpg"
        );
    }

    #[test]
    fn keeps_eps_and_singles_when_asked() {
        let mut server = mockito::Server::new();
        // The artist request carries the requested country; `next` links are followed as given.
        let mut mocks = mock_token_and_artist(&mut server, "DE");
        mocks.push(mock_page_2(&mut server));

        let catalog = fetch(&server, "DE", Include::ALL, &()).unwrap();

        mocks.iter().for_each(Mock::assert);
        let types: Vec<_> = catalog.releases.iter().map(|r| r.release_type).collect();
        assert_eq!(
            types,
            [
                ReleaseType::Album,
                ReleaseType::Album,
                ReleaseType::Album,
                ReleaseType::Ep,
                ReleaseType::Single,
                ReleaseType::Album,
            ]
        );
        assert_eq!(catalog.releases[4].images, []); // no cover art
        assert_eq!(catalog.releases[4].formats, Formats::default()); // no mediaTags
    }

    #[test]
    fn waits_out_rate_limiting() {
        struct Count(std::cell::Cell<u32>);
        impl RetryObserver for Count {
            fn waiting(&self, wait: Wait) {
                assert_eq!(wait.status, 429);
                self.0.set(self.0.get() + 1);
            }
        }

        let mut server = mockito::Server::new();
        let mut mocks = mock_token_and_artist(&mut server, "US");
        mocks.push(
            server
                .mock("GET", PAGE_2)
                .with_status(429)
                .with_header("retry-after", "0")
                .create(),
        );
        mocks.push(mock_page_2(&mut server));
        let waits = Count(std::cell::Cell::new(0));

        let catalog = fetch(&server, "US", Include::ALBUMS, &waits).unwrap();

        mocks.iter().for_each(Mock::assert);
        assert_eq!(catalog.releases.len(), 4);
        assert_eq!(waits.0.get(), 1);
    }

    #[test]
    fn reports_an_unknown_artist() {
        let mut server = mockito::Server::new();
        server
            .mock("POST", "/v1/oauth2/token")
            .with_body(fixture("token.json"))
            .create();
        server
            .mock(
                "GET",
                "/v2/artists/4242?countryCode=US&include=albums.coverArt",
            )
            .with_status(404)
            .with_body(r#"{"errors":[{"code":"NOT_FOUND","detail":"Artist not found"}]}"#)
            .create();

        let err = fetch(&server, "US", Include::ALBUMS, &()).unwrap_err();

        assert_eq!(
            err.to_string(),
            "TIDAL has no artist with ID 4242 (catalog country: US)"
        );
    }

    fn fetch_album_1003(server: &ServerGuard, country: &str) -> Result<Release> {
        let endpoints = Endpoints {
            token_url: format!("{}/v1/oauth2/token", server.url()),
            api_base: format!("{}/v2", server.url()),
        };
        let credentials = Credentials {
            client_id: "id".into(),
            client_secret: "secret".into(),
        };
        let client = Client::new(Service::Tidal, RetryPolicy::default(), &());
        fetch_album(&client, &endpoints, &credentials, "1003", country)
    }

    #[test]
    fn reads_an_album_and_its_still_covers() {
        let mut server = mockito::Server::new();
        let mocks = [
            server
                .mock("POST", "/v1/oauth2/token")
                .with_body(fixture("token.json"))
                .create(),
            server
                .mock("GET", "/v2/albums/1003?countryCode=DE&include=coverArt")
                .match_header("authorization", BEARER)
                .match_header("accept", ACCEPT)
                .with_body(fixture("album.json"))
                .create(),
        ];

        let album = fetch_album_1003(&server, "DE").unwrap();

        mocks.iter().for_each(Mock::assert);
        let image = |size: u32| Image {
            url: format!("https://resources.tidal.com/images/roundhouse/{size}x{size}.jpg"),
            width: Some(size),
            height: Some(size),
        };
        assert_eq!(
            album,
            Release {
                id: "1003".to_owned(),
                title: "Live at the Roundhouse".to_owned(),
                release_date: "2019-11-22".to_owned(),
                release_type: ReleaseType::Album,
                url: "https://tidal.com/album/1003/u".to_owned(),
                // The animated cover is skipped.
                images: vec![image(1280), image(640), image(80)],
                formats: Formats {
                    lossless: true,
                    hires: false,
                    atmos: true
                },
                by_artist: true,
            }
        );
    }

    #[test]
    fn reports_an_unknown_album() {
        let mut server = mockito::Server::new();
        server
            .mock("POST", "/v1/oauth2/token")
            .with_body(fixture("token.json"))
            .create();
        server
            .mock("GET", "/v2/albums/1003?countryCode=US&include=coverArt")
            .with_status(404)
            .with_body(
                r#"{"errors":[{"status":"404","code":"NOT_FOUND","detail":"Resource not found"}]}"#,
            )
            .create();

        let err = fetch_album_1003(&server, "US").unwrap_err();

        assert_eq!(
            err.to_string(),
            "TIDAL has no album with ID 1003 (catalog country: US)"
        );
    }

    #[test]
    fn next_page_url_resolves_relative_links_and_restores_the_include() {
        let endpoints = Endpoints::tidal();
        let links = |next: &str| Links {
            next: Some(next.to_owned()),
        };
        assert_eq!(
            next_page_url(
                &endpoints,
                links("/artists/1/relationships/albums?countryCode=US&page%5Bcursor%5D=x")
            )
            .unwrap(),
            "https://openapi.tidal.com/v2/artists/1/relationships/albums?countryCode=US&page%5Bcursor%5D=x&include=albums.coverArt"
        );
        assert_eq!(
            next_page_url(
                &endpoints,
                links("/artists/1/relationships/albums?include=albums.coverArt&page%5Bcursor%5D=x")
            )
            .unwrap(),
            "https://openapi.tidal.com/v2/artists/1/relationships/albums?include=albums.coverArt&page%5Bcursor%5D=x"
        );
        assert_eq!(next_page_url(&endpoints, Links::default()), None);
    }

    #[test]
    fn display_title_appends_the_version_unless_the_title_has_it() {
        assert_eq!(display_title("Songs", None), "Songs");
        assert_eq!(display_title("Songs", Some(" ")), "Songs");
        assert_eq!(display_title("Songs", Some("Live")), "Songs (Live)");
        assert_eq!(display_title("Songs (Live)", Some("live")), "Songs (Live)");
    }

    #[test]
    fn media_tags_name_the_formats() {
        let tags = |tags: &[&str]| formats(&tags.iter().map(|&t| t.to_owned()).collect::<Vec<_>>());
        assert_eq!(tags(&[]), Formats::default());
        assert_eq!(
            tags(&["HIRES_LOSSLESS", "LOSSLESS"]),
            Formats {
                lossless: true,
                hires: true,
                atmos: false
            }
        );
        assert_eq!(
            tags(&["dolby_atmos", "SOMETHING_NEW"]),
            Formats {
                atmos: true,
                ..Formats::default()
            }
        );
    }

    #[test]
    fn release_types_follow_tidals_album_type() {
        assert_eq!(release_type(Some("ALBUM")), ReleaseType::Album);
        assert_eq!(release_type(Some("EP")), ReleaseType::Ep);
        assert_eq!(release_type(Some("SINGLE")), ReleaseType::Single);
        assert_eq!(release_type(Some("SOMETHING_NEW")), ReleaseType::Album);
        assert_eq!(release_type(None), ReleaseType::Album);
    }
}
