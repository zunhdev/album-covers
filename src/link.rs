//! Recognizes artist and album links.
//!
//! Accepted forms (the scheme is optional; query strings and fragments are ignored):
//!
//! | Page          | Forms |
//! | ------------- | ----- |
//! | Spotify artist | `https://open.spotify.com/artist/<id>`, `https://open.spotify.com/intl-de/artist/<id>`, `spotify:artist:<id>` |
//! | TIDAL artist  | `https://tidal.com/artist/<id>`, `https://tidal.com/browse/artist/<id>`, `https://listen.tidal.com/artist/<id>` |
//! | TIDAL album   | `https://tidal.com/album/<id>`, `https://tidal.com/browse/album/<id>`, `https://listen.tidal.com/album/<id>` |
//!
//! Spotify IDs are base-62 strings; TIDAL IDs are decimal numbers. Spotify album
//! links are recognized only to say that they aren't supported.

use std::str::FromStr;

use crate::catalog::Service;

/// Example links shown in error messages.
pub const EXAMPLES: &str = "https://tidal.com/artist/3974492, https://tidal.com/album/6674220 \
     or https://open.spotify.com/artist/4Z8W4fKeB5YxbusRsdQVPb";

/// A parsed link: what `covers` should look up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// An artist on either service: list the artist's albums.
    Artist { service: Service, id: String },
    /// An album on TIDAL: print its cover.
    TidalAlbum { id: String },
}

impl Link {
    /// The service the link points to.
    #[must_use]
    pub const fn service(&self) -> Service {
        match self {
            Self::Artist { service, .. } => *service,
            Self::TidalAlbum { .. } => Service::Tidal,
        }
    }
}

/// Why a string is not a supported link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("not a Spotify or TIDAL link (try something like {EXAMPLES})")]
    Unsupported,
    #[error("this link does not point to an artist or an album (try something like {EXAMPLES})")]
    UnsupportedPage,
    #[error(
        "album links work for TIDAL only; for Spotify, use the artist's link \
         (like https://open.spotify.com/artist/4Z8W4fKeB5YxbusRsdQVPb)"
    )]
    SpotifyAlbum,
    #[error("the ID in this link looks malformed")]
    InvalidId,
}

impl FromStr for Link {
    type Err = LinkError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let text = input.trim();

        let (service, page, id) = if let Some(rest) = text.strip_prefix("spotify:") {
            let (page, id) = rest.split_once(':').ok_or(LinkError::UnsupportedPage)?;
            (Service::Spotify, page, id)
        } else {
            let (host, path) = split_url(text);
            let service = if host.eq_ignore_ascii_case("open.spotify.com") {
                Service::Spotify
            } else if ["tidal.com", "www.tidal.com", "listen.tidal.com"]
                .iter()
                .any(|known| host.eq_ignore_ascii_case(known))
            {
                Service::Tidal
            } else {
                return Err(LinkError::Unsupported);
            };

            let mut segments = path.split('/').filter(|segment| !segment.is_empty());
            let mut page = segments.next().ok_or(LinkError::UnsupportedPage)?;
            // Skip locale prefixes ("/intl-de/artist/…") and TIDAL's older "/browse/artist/…".
            if page.starts_with("intl-") || page == "browse" {
                page = segments.next().ok_or(LinkError::UnsupportedPage)?;
            }
            (service, page, segments.next().unwrap_or_default())
        };

        match (service, page) {
            (_, "artist") => Ok(Self::Artist {
                service,
                id: valid_id(service, id)?,
            }),
            (Service::Tidal, "album") => Ok(Self::TidalAlbum {
                id: valid_id(service, id)?,
            }),
            (Service::Spotify, "album") => Err(LinkError::SpotifyAlbum),
            _ => Err(LinkError::UnsupportedPage),
        }
    }
}

/// `id` as an owned string, if it has the form of `service`'s IDs.
fn valid_id(service: Service, id: &str) -> Result<String, LinkError> {
    let valid = match service {
        Service::Spotify => id.bytes().all(|c| c.is_ascii_alphanumeric()),
        Service::Tidal => id.bytes().all(|c| c.is_ascii_digit()),
    };
    if id.is_empty() || !valid {
        return Err(LinkError::InvalidId);
    }
    Ok(id.to_owned())
}

/// Splits a URL (with or without scheme) into host and path, dropping
/// userinfo, port, query and fragment.
fn split_url(text: &str) -> (&str, &str) {
    let rest = text.split_once("://").map_or(text, |(_, rest)| rest);
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split_once(':').map_or(host, |(host, _)| host);
    (host, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> Result<Link, LinkError> {
        input.parse::<Link>()
    }

    fn artist(service: Service, id: &str) -> Link {
        Link::Artist {
            service,
            id: id.to_owned(),
        }
    }

    #[test]
    fn parses_spotify_artist_links() {
        let id = "7kWnE981vITXDnAD2cZmCV";
        for input in [
            "https://open.spotify.com/artist/7kWnE981vITXDnAD2cZmCV",
            "https://open.spotify.com/artist/7kWnE981vITXDnAD2cZmCV?si=abc123",
            "https://open.spotify.com/intl-de/artist/7kWnE981vITXDnAD2cZmCV",
            "open.spotify.com/artist/7kWnE981vITXDnAD2cZmCV/",
            "spotify:artist:7kWnE981vITXDnAD2cZmCV",
        ] {
            assert_eq!(parse(input), Ok(artist(Service::Spotify, id)), "{input}");
        }
        assert_eq!(
            parse("  http://OPEN.SPOTIFY.COM/artist/abc#top \n"),
            Ok(artist(Service::Spotify, "abc"))
        );
    }

    #[test]
    fn parses_tidal_artist_links() {
        for input in [
            "https://tidal.com/artist/3346",
            "https://tidal.com/artist/3346/u",
            "https://tidal.com/browse/artist/3346",
            "https://listen.tidal.com/artist/3346",
            "https://www.tidal.com/browse/artist/3346?u",
            "tidal.com/artist/3346/albums",
        ] {
            assert_eq!(parse(input), Ok(artist(Service::Tidal, "3346")), "{input}");
        }
    }

    #[test]
    fn parses_tidal_album_links() {
        for input in [
            "https://tidal.com/album/300489840/u",
            "https://tidal.com/album/300489840",
            "https://tidal.com/browse/album/300489840",
            "https://listen.tidal.com/album/300489840",
            "https://www.tidal.com/browse/album/300489840?play=true",
            "tidal.com/album/300489840/track/300489841",
        ] {
            assert_eq!(
                parse(input),
                Ok(Link::TidalAlbum {
                    id: "300489840".to_owned()
                }),
                "{input}"
            );
        }
        assert_eq!(
            parse("https://tidal.com/album/300489840/u")
                .unwrap()
                .service(),
            Service::Tidal
        );
    }

    #[test]
    fn rejects_links_to_other_sites() {
        for input in [
            "not a url",
            "",
            "https://example.com/artist/7kWnE981vITXDnAD2cZmCV",
            "https://open.spotify.com.evil.example/artist/abc",
            "https://nottidal.com/artist/1",
        ] {
            assert_eq!(parse(input), Err(LinkError::Unsupported), "{input}");
        }
    }

    #[test]
    fn rejects_links_to_other_pages() {
        for input in [
            "https://tidal.com/browse/track/12345",
            "https://tidal.com/playlist/0a1b2c3d",
            "https://open.spotify.com/playlist/7kWnE981vITXDnAD2cZmCV",
            "https://open.spotify.com/",
            "https://tidal.com/",
            "spotify:track:abc",
            "spotify:artist",
        ] {
            assert_eq!(parse(input), Err(LinkError::UnsupportedPage), "{input}");
        }
    }

    #[test]
    fn rejects_spotify_album_links() {
        for input in [
            "https://open.spotify.com/album/7kWnE981vITXDnAD2cZmCV",
            "https://open.spotify.com/intl-de/album/7kWnE981vITXDnAD2cZmCV",
            "spotify:album:abc",
        ] {
            assert_eq!(parse(input), Err(LinkError::SpotifyAlbum), "{input}");
        }
    }

    #[test]
    fn rejects_malformed_ids() {
        for input in [
            "https://open.spotify.com/artist/not-valid_underscore",
            "https://open.spotify.com/artist",
            "https://tidal.com/artist/abc",
            "https://tidal.com/album/abc",
            "https://tidal.com/album",
            "spotify:artist:",
        ] {
            assert_eq!(parse(input), Err(LinkError::InvalidId), "{input}");
        }
    }
}
