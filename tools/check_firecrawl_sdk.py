"""Run the optional firecrawl-py 4.63.0 checks on a trusted XYZSearch trial server."""
import argparse
import os

from compare_firecrawl import BOOKS, EXAMPLE, JS, origin


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--candidate', required=True, type=origin)
    args = parser.parse_args()
    token = os.getenv('XYZ_MCP_TOKEN')
    if not token:
        parser.error('set XYZ_MCP_TOKEN')
    from firecrawl import Firecrawl
    from firecrawl.v2.utils.error_handler import FirecrawlError

    client = Firecrawl(api_url=args.candidate.geturl().rstrip('/'), api_key=token, max_retries=1)
    example = client.scrape(EXAMPLE, formats=['markdown', 'links'], max_age=0,
                            timeout=11000, skip_tls_verification=False)
    assert 'documentation examples' in example.markdown.lower()
    assert example.metadata.status_code == 200 and example.metadata.scrape_id
    assert example.metadata.content_type.startswith('text/html')
    print('v2 scrape and typed metadata OK')

    js = client.scrape(JS, formats=['markdown'], max_age=0, timeout=11000)
    assert 'Albert Einstein' in js.markdown
    print('JS Markdown OK')

    links = client.map(BOOKS, limit=3).links
    assert len(links) == 3 and all(link.url.startswith(BOOKS) for link in links)
    print('Map OK')

    query = 'Python tutorial'
    results = client.search(query, limit=2, timeout=15000).web
    assert len(results) == 2 and any(hit.url.startswith('https://docs.python.org/') for hit in results)
    print('Search with timeout OK')

    pages = client.search(query, limit=1, scrape_options={'formats': ['markdown']}).web
    assert len(pages) == 1 and 'Python' in pages[0].markdown
    print('Search with Markdown OK')

    legacy = client.v1.scrape_url(EXAMPLE, formats=['markdown'])
    assert 'documentation examples' in legacy.markdown.lower()
    print('v1 scrape OK')

    try:
        client.scrape('http://127.0.0.1/', formats=['markdown'])
    except FirecrawlError as error:
        assert error.status_code == 422 and 'unknown field' not in str(error)
    else:
        raise AssertionError('private URL accepted')
    print('Private URL refusal OK')


if __name__ == '__main__':
    main()
