# onuronOS — প্ল্যান (মোবাইল OS)

> Rust userspace, Linux LTS 6.6, AGPLv3। স্বতন্ত্র Linux-ভিত্তিক মোবাইল OS —
> AOSP ফর্ক নয়। নিয়ম: `AGENTS.md` — প্রমাণ ছাড়া maturity আপগ্রেড নয়;
> simulated হলে ব্যাজ।

এই ফাইলটি শুধু সূচি। অবস্থা, সংখ্যা বা অগ্রগতির দাবি এখানে পুনরাবৃত্তি করা হয়
না — প্রতিটি দাবির একটাই উৎস আছে, নিচের সারণি অনুযায়ী:

| কী জানতে চান | একমাত্র উৎস |
|---|---|
| এখন কী অবস্থা (বর্ণনামূলক) | [`docs/improvement-plan.md`](docs/improvement-plan.md) |
| ফিচার-ভিত্তিক স্ট্যাটাস টেবিল (Implemented / Tested / Hardware) | [`docs/maturity.toml`](docs/maturity.toml) (রেন্ডার: `README.md`) |
| কাজের ক্রম, acceptance, ঝুঁকি | [`docs/development-plan.md`](docs/development-plan.md) |
| নিরাপত্তা আর্কিটেকচার ও স্ট্যাটাস লেজার | [`docs/security.md`](docs/security.md) |
| ফেজ ও মাইলস্টোন গেট | [`docs/roadmap.md`](docs/roadmap.md) |
| রিলিজ-গেট চেকলিস্ট | [`docs/completion-checklist.md`](docs/completion-checklist.md) |
| আর্কিটেকচার সিদ্ধান্ত (ADR) | [`docs/adr/`](docs/adr/) |
| প্যাকেজিং মানচিত্র | [`docs/packaging.md`](docs/packaging.md) |

ইতিহাস (কোন PR-এ কী হয়েছে) `docs/improvement-plan.md`-এ থাকে; এই ফাইলে
তারিখভিত্তিক লগ রাখা হয় না। নতুন দাবি যোগ করার আগে সংশ্লিষ্ট উৎসটি
আপডেট করুন — `build/test_status_consistency.py` এই সূচির লিংক ও stale
মার্কার থেকে ড্রিফট ধরে।
