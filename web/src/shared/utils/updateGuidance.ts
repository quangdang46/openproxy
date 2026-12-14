/**
 * Update guidance for the Sidebar (feature-matrix gap U2).
 *
 * `POST /api/version/update` is gated to production builds (403
 * `{success:false, message}` otherwise) and restarts the server on
 * apply (`crates/server/src/misc_routes.rs` `version_update_post`);
 * there is no updater status port to poll. The modal therefore
 * surfaces the CLI update commands plus the install script /
 * changelog instead of promising a tracked in-app install.
 */

import { translate } from "@/i18n/runtime";

export const UPDATE_CHECK_CMD = "openproxy settings update --check";
export const UPDATE_APPLY_CMD = "openproxy settings update --apply";

interface UpdateGuidance {
  headline: string;
  body: string;
  checkCmd: string;
  applyCmd: string;
}

function cleanVersion(value: string | null | undefined): string {
  return typeof value === "string" ? value.trim().replace(/^v/i, "") : "";
}

export function buildUpdateGuidance(
  latestVersion: string | null | undefined,
  currentVersion?: string | null,
): UpdateGuidance {
  const latest = cleanVersion(latestVersion);
  const current = cleanVersion(currentVersion);
  const headline = latest
    ? translate(
        "OpenProxy v{0} is available{1}.",
        latest,
        current ? ` ${translate("(you are on v{0})", current)}` : "",
      )
    : translate("A new OpenProxy version is available.");
  return {
    headline,
    body: "This dashboard can't install updates itself. Run the update from a terminal instead, then restart OpenProxy:",
    checkCmd: UPDATE_CHECK_CMD,
    applyCmd: UPDATE_APPLY_CMD,
  };
}
