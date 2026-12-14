"use client";

// Lazy-loaded by PxpipePageClient so the recharts vendor chunk is only
// downloaded when there is timeline data to plot (same pattern as
// usage/UsageChartInner).
import {
  AreaChart,
  Area,
  XAxis,
  YAxis,
  CartesianGrid,
  Tooltip,
  ResponsiveContainer,
} from "recharts";

interface PxpipeChartProps {
  timeline: any[];
  fmtTokens: (n: number) => string;
}

export default function PxpipeChart({ timeline, fmtTokens }: PxpipeChartProps) {
  return (
    <ResponsiveContainer width="100%" height={220}>
      <AreaChart data={timeline} margin={{ top: 4, right: 8, left: 0, bottom: 0 }}>
        <defs>
          <linearGradient id="gradPxpipe" x1="0" y1="0" x2="0" y2="1">
            <stop offset="5%" stopColor="#10b981" stopOpacity={0.25} />
            <stop offset="95%" stopColor="#10b981" stopOpacity={0} />
          </linearGradient>
        </defs>
        <CartesianGrid strokeDasharray="3 3" strokeOpacity={0.2} />
        <XAxis dataKey="date" tick={{ fontSize: 11 }} tickFormatter={(d: any) => String(d).slice(5)} />
        <YAxis tick={{ fontSize: 11 }} tickFormatter={(v: any) => fmtTokens(Number(v))} width={48} />
        <Tooltip formatter={(v: any) => [fmtTokens(Number(v)), "Tokens saved"]} labelFormatter={(d: any) => String(d)} />
        <Area type="monotone" dataKey="tokensSavedEst" stroke="#10b981" fill="url(#gradPxpipe)" strokeWidth={2} />
      </AreaChart>
    </ResponsiveContainer>
  );
}
