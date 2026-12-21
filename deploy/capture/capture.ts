
// XYZSearch v2 screenshot adapter, compiled with Firecrawl's api.ts.
app.post('/v2/scrape', async (req: Request, res: Response) => {
  const { url, formats } = req.body ?? {};
  if (typeof url !== 'string' || url.length > 4096 ||
      !Array.isArray(formats) || formats.length !== 1 || formats[0] !== 'screenshot') {
    res.status(400).json({ success: false });
    return;
  }
  if (pageSemaphore.getAvailablePermits() === 0) {
    res.status(503).json({ success: false });
    return;
  }
  await pageSemaphore.acquire();
  let context: BrowserContext | undefined;
  try {
    await assertSafeTargetUrl(url);
    const session = await createContext();
    context = session.context;
    const page = await context.newPage();
    await guardBrowser(page, session.securityState, url, req.body.robotsPolicy, true);
    const response = await page.goto(url, { waitUntil: 'load', timeout: 15000 });
    if (!response?.ok() || session.securityState.blockedNavigationRequestUrl) {
      res.status(502).json({ success: false });
      return;
    }
    await page.waitForTimeout(500);
    if (session.securityState.blockedNavigationRequestUrl || page.url() !== url) throw new Error('Page changed');
    const image = await page.screenshot({ type: 'jpeg', quality: 80, timeout: 4000 });
    if (image.length > 1499000) {
      res.status(413).json({ success: false });
      return;
    }
    res.json({ success: true, data: { screenshot: 'data:image/jpeg;base64,' + image.toString('base64') } });
  } catch (error) {
    res.status(error instanceof InsecureConnectionError ? 403 : 502).json({ success: false });
  } finally {
    await context?.close().catch(() => {});
    pageSemaphore.release();
  }
});
