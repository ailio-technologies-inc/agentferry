# site/: https://agentferry.ailio.dev

The landing page. Static files in `public/`, served by the Cloudflare Pages project `agentferry-site`. The project, its custom
domain, the DNS record and the deploy token are Terraform in ailio-technologies-inc/infra (`infra/terraform/ailio/agentferry.tf`).

## Update it

1. Edit `public/` (the page is `public/index.html`; it loads only files under `public/assets/`).
2. `node site/check.mjs`: every file the page names exists, and the CSP's script hashes in `public/_headers` match the page's
   inline `<script>` blocks. It prints the new hashes when you change one.
3. Preview: `python3 -m http.server 8765 --bind 127.0.0.1 --directory site/public`, then http://127.0.0.1:8765/.
4. Merge to main. `.github/workflows/site.yml` runs the check and `wrangler pages deploy` on every push to main that touches `site/`.

This folder is the page's source: edit it here. It uses the shared Ailio project template, copied from paddock's page
(ailio-technologies-inc/paddock, `site/public/`): the same `:root` tokens, fonts, nav and footer lockup, and the
design kit in `assets/` (the `design-taste-frontend` skill's files, unchanged). Keep the page's CSS close to paddock's so
the project sites stay alike; only the content differs. The kit's gate state lives in `site/.taste-skill/` (ignored by
git); run the gate from `site/` as `gate.mjs public/index.html --root public`.

The page's own files: `img/flow.svg` (the hero diagram), `img/paths.svg` and `img/paths-tall.svg` (how machines connect,
wide and for phones), `img/ailio-wordmark-ink.png` (the Ailio wordmark), `favicon.svg` (a copy of `docs/assets/icon.svg`)
and `share.jpg` (the 1200x630 share image, the hero at 1200 wide). `_redirects` sends `/install.sh` to the installer on
main, so the page can show `curl -fsSL https://agentferry.ailio.dev/install.sh | sh`.

## Headers

`public/_headers`: a CSP with no inline script but the one hashed one, `nosniff`, `X-Frame-Options: DENY`, a referrer and a
permissions policy. HSTS is the zone's. The `*.pages.dev` names send `X-Robots-Tag: noindex`; agentferry.ailio.dev is meant to
be indexed (infra's `noindex.tf` exempts it from the zone's noindex rule).

## Deploy credentials

The deploy job runs in the Actions environment `site`, which only `main` may deploy from, and reads its two environment
secrets: `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_PAGES_TOKEN`, a token that holds Pages Write only (no Workers, DNS or zone
rights), made by infra's Terraform. Pull requests run the check and never see them. To set or rotate the token, from an infra
checkout:

    infra/terraform/ailio/tf.sh output -raw agentferry_site_deploy_token | gh secret set CLOUDFLARE_PAGES_TOKEN --env site -R ailio-technologies-inc/agentferry

A manual deploy: `npx wrangler@4.162.0 pages deploy site/public --project-name agentferry-site --branch main`, signed in as
someone with access to the account.
