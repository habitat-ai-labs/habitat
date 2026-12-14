---
name: city
description: The weather in one city over a range of dates; a child in the orchestration examples
goal: Report the weather in {{city}} from {{start}} to {{end}}
done_when: >
  report.md has a title line `# {{city}}` and one line per day from {{start}}
  to {{end}}, each with the date, the maximum and minimum temperature and the
  rain, matching Open-Meteo's answer
inputs: [city, start, end]
budget_usd: 0.1
allow_domains: [open-meteo.com]
tools: [web.fetch, file.write, file.read]
exports: [report.md]
reasoning: low
---
1. Find {{city}} with
   https://geocoding-api.open-meteo.com/v1/search?name={{city}}&count=5
   and take the best-known place with that name (the capital or largest city),
   not the first result if it is a small town elsewhere.
2. Get its forecast with
   https://api.open-meteo.com/v1/forecast?latitude=LAT&longitude=LON&daily=temperature_2m_max,temperature_2m_min,precipitation_sum&timezone=auto&start_date={{start}}&end_date={{end}}
3. Write report.md: the title line `# {{city}}`, then exactly one line per day,
   in this format, with the values exactly as in the answer:

   2026-12-21 | max 10.2 °C | min 4.1 °C | rain 0.0 mm

4. Read report.md back and check every number against the answer, then finish.
