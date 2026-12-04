"""Files for the hidden tests of the importers, for the company of kit.DATA."""

NORDBANK = (
    "Buchungstag;Betrag;Waehrung;Verwendungszweck;Auftraggeber\n"
    "10.02.2026;5.950,00;EUR;Rechnung INV-2026-0001;Hafenkontor KG\n"
    "11.02.2026;40,00;EUR;INV-2026-0002 Teil 1;Hafenkontor KG\n"
    "11.02.2026;40,00;EUR;inv-2026-0002   teil 1;Hafenkontor KG\n"
    "12.02.2026;-12,90;EUR;Kontofuehrung Februar;Nordbank AG\n"
    "12.02.2026;250,00;EUR;Danke fuer die schnelle Lieferung;Hafenkontor KG\n"
    "soon;60,00;EUR;INV-2026-0002 Teil 2;Hafenkontor KG\n"
)

PACIFIC = (
    "Date,Amount,Currency,Memo,Payer\n"
    '02/10/2026,"5,950.00",EUR,Invoice INV-2026-0001,Hafenkontor KG\n'
    "02/11/2026,40.00,EUR,INV-2026-0002 part 1,Hafenkontor KG\n"
    "02/12/2026,60.00,EUR,INV-2026-0002 part 2,Hafenkontor KG\n"
)

INVOICES = (
    "customer,currency,issue_date,terms,description,quantity,unit_price,category\n"
    "C0001,EUR,2026-03-01,Net 30,Widget,2,50.00,standard\n"
    "C0001,EUR,2026-03-02,Net 30,Consulting hours,1.5,80.00,standard\n"
    'C0002,EUR,2026-03-03,Net 30,Machine,1,"1,250.00",standard\n'
    "C0002,EUR,3 March 2026,Net 30,Widget,1,50.00,standard\n"
)

NOT_A_BANK_FILE = "one,two\n1,2\n"
