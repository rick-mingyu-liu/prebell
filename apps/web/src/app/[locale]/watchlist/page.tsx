import type { Metadata } from "next";
import { getTranslations, setRequestLocale } from "next-intl/server";
import WatchlistView from "@/components/WatchlistView";
import type { Locale } from "@/i18n/routing";
import { getDb } from "@/lib/db";
import { todayEt } from "@/lib/earnings";
import { pairedAlternates } from "@/lib/seo";
import { loadWatchlist } from "@/lib/tracked";

// Unlisted (Rick, 2026-12-11): not indexed, not in the sitemap, and no link to it from any other page.
export async function generateMetadata({ params }: PageProps<"/[locale]/watchlist">): Promise<Metadata> {
  const { locale } = await params;
  const t = await getTranslations({ locale });
  return {
    title: t("watchlist.title"),
    description: t("watchlist.description"),
    alternates: pairedAlternates(locale, "/watchlist"),
    robots: { index: false },
  };
}

export default async function WatchlistPage({ params }: PageProps<"/[locale]/watchlist">) {
  const locale = (await params).locale as Locale;
  setRequestLocale(locale);
  const today = todayEt();
  const data = await loadWatchlist(getDb(), locale, today);
  return <WatchlistView data={data} locale={locale} today={today} />;
}
